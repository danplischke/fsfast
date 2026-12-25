//! Request construction against an in-process mock: Shared Key signatures
//! recomputed from what arrived on the wire, the ADLS Gen2 rename (and its
//! fallback to Copy Blob + Delete), error-code mapping, and retries of
//! throttled requests. Runs without external services.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use common::mock::{Mock, Reply, Seen};
use fsfast_azure::AzureBlobFileSystem;
use fsfast_azure::auth::SharedKey;
use fsfast_azure::connstr::DEVSTORE_ACCOUNT_KEY;
use fsfast_core::{
    ByteRange, Detail, ErrorKind, FileInfo, FileSystem, Options, ReadOptions, Value,
};
use fsfast_http_transport::header::{HeaderName, HeaderValue};
use fsfast_http_transport::{Method, Request};
use fsfast_testkit::ledger;

fn fs(mock: &Mock, extra: &[(&str, Value)]) -> AzureBlobFileSystem {
    let mut o: Options = extra
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.clone()))
        .collect();
    o.insert("account_name".into(), Value::Str("acct".into()));
    o.insert(
        "account_key".into(),
        Value::Str(DEVSTORE_ACCOUNT_KEY.into()),
    );
    o.insert(
        "account_host".into(),
        Value::Str(format!("{}/acct", mock.url())),
    );
    AzureBlobFileSystem::from_options_with_env(o, &|_| None).unwrap()
}

/// Recompute the Shared Key signature of a request as received.
fn verify_signature(mock: &Mock, s: &Seen) {
    let url = if s.query.is_empty() {
        format!("{}{}", mock.url(), s.path)
    } else {
        format!("{}{}?{}", mock.url(), s.path, s.query)
    };
    let mut req = Request::new(Method::from_bytes(s.method.as_bytes()).unwrap(), &url).unwrap();
    for (k, v) in &s.headers {
        let name = HeaderName::from_bytes(k.as_ref()).unwrap();
        let value = HeaderValue::from_bytes(v.as_bytes()).unwrap();
        req.headers_mut().insert(name, value);
    }
    let key = SharedKey::new("acct", DEVSTORE_ACCOUNT_KEY).unwrap();
    let sts = key.string_to_sign(&s.method, req.url(), req.headers(), s.body.len() as u64);
    assert_eq!(
        s.header("authorization"),
        Some(key.authorization(&sts).as_str()),
        "{} {}",
        s.method,
        url
    );
}

#[tokio::test]
async fn hns_rename_is_one_signed_request() {
    let mock = Mock::start(|s: &Seen| {
        if s.method == "PUT" && s.path.starts_with("/dfs/") {
            return Reply::new(201);
        }
        Reply::azure_error(500, "InternalError")
    })
    .await;
    let dfs = format!("{}/dfs/acct", mock.url());
    let fs = fs(
        &mock,
        &[
            ("hns", Value::Bool(true)),
            ("dfs_endpoint", Value::Str(dfs)),
        ],
    );
    assert!(fs.capabilities().atomic_rename);
    fs.mv_file("c/old name/ü", "c/new name").await.unwrap();
    let seen = mock.seen();
    assert_eq!(seen.len(), 1);
    let s = &seen[0];
    assert_eq!(s.path, "/dfs/acct/c/new%20name");
    assert_eq!(s.query, "mode=legacy");
    assert_eq!(s.header("x-ms-rename-source"), Some("/c/old%20name/%C3%BC"));
    verify_signature(&mock, s);
}

#[tokio::test]
async fn hns_rename_falls_back_to_copy() {
    let mock = Mock::start(|s: &Seen| match (s.method.as_str(), s.path.as_str()) {
        ("PUT", p) if p.starts_with("/dfs/") => {
            Reply::azure_error(409, "EndpointUnsupportedAccountFeatures")
        }
        ("PUT", "/acct/c/b") => Reply::new(202)
            .header("x-ms-copy-status", "success")
            .header("x-ms-copy-id", "1"),
        ("DELETE", "/acct/c/a") => Reply::new(202),
        _ => Reply::azure_error(400, "InvalidUri"),
    })
    .await;
    let dfs = format!("{}/dfs/acct", mock.url());
    let fs = fs(
        &mock,
        &[
            ("hns", Value::Bool(true)),
            ("dfs_endpoint", Value::Str(dfs)),
        ],
    );
    fs.mv_file("c/a", "c/b").await.unwrap();
    let seen = mock.seen();
    assert_eq!(seen.len(), 3, "{seen:?}");
    assert_eq!(
        seen[1].header("x-ms-copy-source"),
        Some(format!("{}/acct/c/a", mock.url()).as_str())
    );
    for s in &seen {
        verify_signature(&mock, s);
    }
}

#[tokio::test]
async fn pending_copies_are_polled() {
    let polls = Arc::new(AtomicUsize::new(0));
    let p2 = polls.clone();
    let mock = Mock::start(move |s: &Seen| match s.method.as_str() {
        "PUT" => Reply::new(202)
            .header("x-ms-copy-status", "pending")
            .header("x-ms-copy-id", "cid"),
        "HEAD" => {
            let n = p2.fetch_add(1, Ordering::SeqCst);
            let status = if n < 2 { "pending" } else { "success" };
            Reply::new(200)
                .header("content-length", "1")
                .header("x-ms-copy-status", status)
                .header("x-ms-copy-id", "cid")
        }
        _ => Reply::new(400),
    })
    .await;
    let fs = fs(&mock, &[]);
    fs.cp_file("c/a", "c/b").await.unwrap();
    assert_eq!(polls.load(Ordering::SeqCst), 3);

    let mock = Mock::start(|s: &Seen| match s.method.as_str() {
        "PUT" => Reply::new(202)
            .header("x-ms-copy-status", "pending")
            .header("x-ms-copy-id", "cid"),
        _ => Reply::new(200)
            .header("content-length", "1")
            .header("x-ms-copy-status", "failed")
            .header("x-ms-copy-status-description", "500 InternalError")
            .header("x-ms-copy-id", "cid"),
    })
    .await;
    let e = self::fs(&mock, &[])
        .cp_file("c/a", "c/b")
        .await
        .unwrap_err();
    assert_eq!(e.kind(), ErrorKind::Io);
    assert!(e.to_string().contains("failed"), "{e}");
}

#[tokio::test]
async fn throttling_is_retried_and_codes_are_attached() {
    let n = Arc::new(AtomicUsize::new(0));
    let n2 = n.clone();
    let mock = Mock::start(move |s: &Seen| {
        if s.path == "/acct/c/busy" && n2.fetch_add(1, Ordering::SeqCst) < 2 {
            return Reply::azure_error(503, "ServerBusy").header("retry-after", "0");
        }
        match s.path.as_str() {
            "/acct/c/busy" => Reply::new(200)
                .header("content-length", "4")
                .header("etag", "\"0x2\"")
                .header("x-ms-blob-type", "BlockBlob"),
            "/acct/c/locked" => Reply::azure_error(412, "LeaseIdMissing"),
            "/acct/c/denied" => Reply::azure_error(403, "AuthorizationPermissionMismatch"),
            _ => Reply::azure_error(404, "BlobNotFound"),
        }
    })
    .await;
    let fs = fs(&mock, &[]);
    assert_eq!(fs.info("c/busy").await.unwrap().size, 4);
    assert_eq!(n.load(Ordering::SeqCst), 3);
    assert_eq!(fs.stats().snapshot().retries, 2);

    let e = fs.info("c/locked").await.unwrap_err();
    assert_eq!(e.kind(), ErrorKind::PermissionDenied);
    assert!(e.details().contains(&Detail::Code("LeaseIdMissing".into())));
    assert!(e.details().contains(&Detail::Http(412)));
    let e = fs.rm_file("c/denied").await.unwrap_err();
    assert_eq!(e.kind(), ErrorKind::PermissionDenied);
    assert_eq!(e.path(), Some("c/denied"));
}

#[tokio::test]
async fn server_timeout_and_secondary_location() {
    let mock = Mock::start(|_| {
        Reply::new(200)
            .header("content-length", "1")
            .header("etag", "\"0x1\"")
    })
    .await;
    let mut o: Options = Options::new();
    o.insert("connection_string".into(), Value::Str(format!(
        "AccountName=acct;AccountKey={DEVSTORE_ACCOUNT_KEY};BlobEndpoint=http://192.0.2.1/acct;BlobSecondaryEndpoint={}/acct-secondary",
        mock.url()
    )));
    o.insert("location_mode".into(), Value::Str("secondary".into()));
    o.insert("timeout".into(), Value::Int(17));
    let fs = AzureBlobFileSystem::from_options_with_env(o, &|_| None).unwrap();
    fs.info("c/x").await.unwrap();
    let s = &mock.seen()[0];
    assert_eq!(s.path, "/acct-secondary/c/x");
    assert_eq!(s.query, "timeout=17");
}

/// ADR-0004 step 4: with live hints (`TunedHints` + `HintsView`) the
/// filesystem's and a handle's `io_hints()` equal what the backend computed
/// and copied before: `request_size`/`max_concurrency` from the options,
/// 1 MiB / 32 MiB coalescing, and an open-time `block_size` replacing
/// `request_size` (`0` counted as 1).
#[tokio::test]
async fn live_hints_equal_the_copied_values() {
    use fsfast_core::{IoHints, ReadOptions};
    let mock = Mock::start(|s: &Seen| {
        if s.method == "HEAD" && s.path == "/acct/c/b" {
            return Reply::new(200)
                .header("content-length", "10")
                .header("etag", "\"0x1\"")
                .header("last-modified", "Wed, 09 Dec 2026 10:00:00 GMT")
                .header("x-ms-blob-type", "BlockBlob");
        }
        Reply::new(500)
    })
    .await;
    for (extra, rs, mc) in [
        (vec![], 8 << 20, 16),
        (
            vec![
                ("request_size", Value::Int(1 << 20)),
                ("max_concurrency", Value::Int(3)),
            ],
            1 << 20,
            3,
        ),
    ] {
        let fs = fs(&mock, &extra);
        let old = IoHints {
            request_size: rs,
            max_concurrency: mc,
            coalesce_gap: 1 << 20,
            max_coalesced: 32 << 20,
        };
        assert_eq!(fs.io_hints(), old);
        for (bs, want) in [(None, rs), (Some(0), 1), (Some(4096), 4096)] {
            let h = fs
                .open_read(
                    "c/b",
                    &ReadOptions {
                        block_size: bs,
                        ..ReadOptions::default()
                    },
                )
                .await
                .unwrap();
            assert_eq!(h.size(), 10);
            assert_eq!(
                h.io_hints(),
                IoHints {
                    request_size: want,
                    ..old
                },
                "block_size {bs:?}"
            );
        }
    }
}

/// A mock container `c` holding one block blob `b` of `data` with ETag
/// `"0x1"`: `Get Blob Properties`, ranged `Get Blob` (412 for another
/// `If-Match`, 416 past the end).
async fn one_blob(data: Vec<u8>) -> Mock {
    Mock::start(move |s: &Seen| {
        let len = data.len();
        if s.path != "/acct/c/b" {
            return Reply::azure_error(404, "BlobNotFound");
        }
        let common = |r: Reply| {
            r.header("etag", "\"0x1\"")
                .header("last-modified", "Tue, 24 Nov 2026 17:27:28 GMT")
                .header("x-ms-creation-time", "Tue, 24 Nov 2026 17:27:28 GMT")
                .header("x-ms-blob-type", "BlockBlob")
                .header("content-type", "application/octet-stream")
        };
        if s.method == "HEAD" {
            return common(Reply::new(200)).header("content-length", &len.to_string());
        }
        if s.header("if-match").is_some_and(|m| m != "\"0x1\"") {
            return Reply::azure_error(412, "ConditionNotMet");
        }
        let Some(range) = s
            .header("x-ms-range")
            .and_then(|r| r.strip_prefix("bytes="))
        else {
            return common(Reply::new(200)).body(data.clone());
        };
        let (a, b) = range.split_once('-').unwrap();
        let a: usize = a.parse().unwrap();
        let b = b.parse::<usize>().map_or(len - 1, |b| b.min(len - 1));
        if a >= len {
            return Reply::azure_error(416, "InvalidRange")
                .header("content-range", &format!("bytes */{len}"));
        }
        common(Reply::new(206))
            .header("content-range", &format!("bytes {a}-{b}/{len}"))
            .body(data[a..=b].to_vec())
    })
    .await
}

/// `read_range` is one `Get Blob` whose headers are the blob's properties;
/// that info, passed back as `ReadOptions::known`, opens a handle without
/// `Get Blob Properties`, pinned to the ETag.
// spec: none
// The read contract of fsfast-core (`FileSystem::read_range`,
// `ReadOptions::known`); request shapes as adlfs/azure-storage-blob send them.
#[tokio::test]
async fn read_range_is_one_get_and_its_info_opens_without_a_head() {
    let data: Vec<u8> = (0..(5u32 << 20) + 7).map(|i| (i * 5) as u8).collect();
    let n = data.len() as u64;
    let mock = one_blob(data.clone()).await;
    let fs = fs(&mock, &[("request_size", Value::Int(1 << 20))]);
    let head_info = fs.info("c/b").await.unwrap();
    let before = mock.seen().len();

    let r = fs
        .read_range(
            "c/b",
            ByteRange::Bounded {
                start: 10,
                end: 1000,
            },
            &ReadOptions::default(),
        )
        .await
        .unwrap();
    let seen: Vec<Seen> = mock.seen().into_iter().skip(before).collect();
    assert_eq!(seen.len(), 1);
    ledger::gate("azure.read_range.small.requests", seen.len() as u64);
    assert_eq!(seen[0].method, "GET");
    assert_eq!(r.range, 10..1000);
    assert_eq!(&r.data[..], &data[10..1000]);
    assert_eq!(r.info, head_info, "the info of a GET is the info of a HEAD");
    assert_eq!(r.info.version.as_deref(), Some("\"0x1\""));

    // Open from that info: no request, and every read carries If-Match.
    let before = mock.seen().len();
    let h = fs
        .open_read("c/b", &ReadOptions::default().with_known(r.info.clone()))
        .await
        .unwrap();
    assert_eq!(
        mock.seen().len(),
        before,
        "known info must replace the HEAD"
    );
    ledger::gate(
        "azure.open_read.known.requests",
        (mock.seen().len() - before) as u64,
    );
    assert_eq!(h.size(), n);
    assert_eq!(
        &h.read_at(1000, data.len() - 1000).await.unwrap()[..],
        &data[1000..]
    );
    let after: Vec<Seen> = mock.seen().into_iter().skip(before).collect();
    assert!(!after.is_empty());
    assert!(
        after
            .iter()
            .all(|s| s.method == "GET" && s.header("if-match") == Some("\"0x1\""))
    );

    // The whole blob: first part, then the rest pinned to its ETag, no
    // properties request and no byte asked for twice.
    let before = mock.seen().len();
    let r = fs
        .read_range("c/b", ByteRange::Full, &ReadOptions::default())
        .await
        .unwrap();
    assert_eq!(r.range, 0..n);
    assert_eq!(&r.data[..], &data[..]);
    let gets: Vec<Seen> = mock.seen().into_iter().skip(before).collect();
    ledger::gate(
        "azure.read_range.5mib_in_1mib_parts.requests",
        gets.len() as u64,
    );
    assert!(gets.iter().all(|s| s.method == "GET"));
    assert!(gets[0].header("if-match").is_none());
    assert!(
        gets[1..]
            .iter()
            .all(|s| s.header("if-match") == Some("\"0x1\""))
    );
    let mut asked: Vec<(u64, u64)> = gets
        .iter()
        .map(|g| {
            let r = g.header("x-ms-range").unwrap().trim_start_matches("bytes=");
            let (a, b) = r.split_once('-').unwrap();
            (a.parse().unwrap(), b.parse::<u64>().unwrap() + 1)
        })
        .collect();
    asked.sort();
    assert_eq!(asked[0].0, 0);
    assert!(asked.windows(2).all(|w| w[0].1 == w[1].0), "{asked:?}");

    // Ranges a single GET cannot describe take the generic path.
    for range in [
        ByteRange::Suffix(9),
        ByteRange::From(n - 5),
        ByteRange::Bounded {
            start: n + 5,
            end: n + 9,
        },
        ByteRange::Bounded { start: 7, end: 7 },
    ] {
        let r = fs
            .read_range("c/b", range, &ReadOptions::default())
            .await
            .unwrap();
        let w = range.resolve(n);
        assert_eq!(r.range, w, "{range:?}");
        assert_eq!(
            &r.data[..],
            &data[w.start as usize..w.end as usize],
            "{range:?}"
        );
        assert_eq!(r.info.size, n, "{range:?}");
    }
}

/// Known metadata that is stale fails the first read with
/// `PreconditionFailed`; metadata that cannot pin is ignored and the
/// properties are fetched.
// spec: none
// The read contract of fsfast-core (`ReadOptions::known`).
#[tokio::test]
async fn stale_or_unpinnable_known_info_is_never_trusted() {
    let mock = one_blob(vec![9u8; 100]).await;
    let fs = fs(&mock, &[]);
    let fresh = fs.info("c/b").await.unwrap();
    let mut stale = fresh.clone();
    stale.set("etag", "\"0x0\"");

    let before = mock.seen().len();
    let h = fs
        .open_read("c/b", &ReadOptions::default().with_known(stale.clone()))
        .await
        .unwrap();
    assert_eq!(mock.seen().len(), before);
    let e = h.read_at(0, 10).await.unwrap_err();
    assert_eq!(e.kind(), ErrorKind::PreconditionFailed, "{e}");
    let mut dst = [0u8; 10];
    let e = h.read_at_into(0, &mut dst).await.unwrap_err();
    assert_eq!(e.kind(), ErrorKind::PreconditionFailed, "{e}");

    let mut no_etag = fresh.clone();
    no_etag.extra.remove("etag");
    let ignored = [
        ("no etag", ReadOptions::default().with_known(no_etag)),
        (
            "unpinned",
            ReadOptions {
                pin_version: false,
                ..ReadOptions::default()
            }
            .with_known(stale.clone()),
        ),
        (
            "other path",
            ReadOptions::default().with_known(FileInfo {
                name: "c/other".into(),
                ..stale.clone()
            }),
        ),
        (
            "directory",
            ReadOptions::default().with_known(FileInfo::directory("c/b")),
        ),
    ];
    for (what, opts) in ignored {
        let before = mock.seen().len();
        let h = fs.open_read("c/b", &opts).await.unwrap();
        let seen: Vec<Seen> = mock.seen().into_iter().skip(before).collect();
        assert_eq!(seen.len(), 1, "{what}");
        assert_eq!(seen[0].method, "HEAD", "{what}");
        assert_eq!(h.read_at(0, 10).await.unwrap().len(), 10, "{what}");
    }
}

/// `read_at_into` returns the bytes `read_at` returns with the same number
/// of pinned GETs, for single-request and parallel reads and at EOF.
// spec: none
// The read contract of fsfast-core (`ReadHandle::read_at_into`).
#[tokio::test]
async fn read_at_into_fills_the_destination_like_read_at() {
    let data: Vec<u8> = (0..(5u32 << 20) + 7).map(|i| (i * 7) as u8).collect();
    let mock = one_blob(data.clone()).await;
    let fs = fs(&mock, &[("request_size", Value::Int(1 << 20))]);
    let h = fs.open_read("c/b", &ReadOptions::default()).await.unwrap();
    assert!(h.fills_caller_buffers());
    let n = data.len();
    let cases = [
        (0usize, 10usize),
        (5, 1 << 20),
        (100, (2 << 20) + 1),
        (0, n),
        (n - 3, 100),
        (n, 10),
        (n + 5, 10),
        (7, 0),
    ];
    for (off, len) in cases {
        let before = mock.seen().len();
        let want = h.read_at(off as u64, len).await.unwrap();
        let plain = mock.seen().len() - before;
        let before = mock.seen().len();
        let mut dst = vec![0xEEu8; len];
        let got = h.read_at_into(off as u64, &mut dst).await.unwrap();
        assert_eq!(got, want.len(), "offset {off} len {len}");
        assert_eq!(&dst[..got], &want[..], "offset {off} len {len}");
        assert!(
            dst[got..].iter().all(|b| *b == 0xEE),
            "offset {off} len {len}"
        );
        let seen: Vec<Seen> = mock.seen().into_iter().skip(before).collect();
        assert_eq!(seen.len(), plain, "offset {off} len {len}");
        assert!(
            seen.iter().all(|s| s.header("if-match") == Some("\"0x1\"")),
            "offset {off} len {len}"
        );
    }
}

/// How many requests the client lets into flight at once: a fresh instance
/// fetches `reads` small blobs from a mock that holds every reply back, and the
/// requests that arrive are counted. Waits (generously: a loaded machine may
/// stall) for `expected` of them, then a moment for any beyond.
async fn first_wave(extra: &[(&str, Value)], reads: usize, expected: usize) -> usize {
    let held = std::time::Duration::from_secs(600);
    let mock = Mock::start(move |_s: &Seen| {
        Reply::new(206)
            .header("content-range", "bytes 0-15/16")
            .header("etag", "\"0x1\"")
            .header("last-modified", "Tue, 24 Nov 2026 17:27:28 GMT")
            .header("x-ms-blob-type", "BlockBlob")
            .body(&b"0123456789abcdef"[..])
            .delay(held)
    })
    .await;
    let fs = fs(&mock, extra);
    let futs: Vec<_> = (0..reads)
        .map(|i| {
            let fs = &fs;
            async move {
                fs.cat_file(&format!("c/f{i}"), fsfast_core::ByteRange::Full)
                    .await
            }
        })
        .collect();
    let mut reading = std::pin::pin!(futures::future::join_all(futs));
    let counted = async {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while mock.seen().len() < expected && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        mock.seen().len()
    };
    tokio::select! {
        _ = &mut reading => panic!("a read ended without a reply"),
        n = counted => n,
    }
}

/// W4r (many small `cat` calls on a fresh instance): the per-host limit
/// starts at its ceiling (64, as S3), so 64 small GETs go out in the first
/// round trip instead of 16 followed by a slow +1-per-window ramp. An
/// explicit `limit_per_host` stays a ceiling for the first wave too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fresh_instance_starts_with_64_requests_per_host() {
    assert_eq!(first_wave(&[], 64, 64).await, 64);
    assert_eq!(
        first_wave(&[("limit_per_host", Value::Int(8))], 32, 8).await,
        8
    );
}

// spec: none
// fsfast's own rule (docs/DST_PLAN.md section 14, decision 3): a create-only
// Put Blob (`If-None-Match: *`) is retried only when the service refused it
// (429, or 503 `ServerBusy`: "The server is currently unable to receive
// requests"). After a failure that leaves it open whether the blob was
// created (here: created, then answered 500), a retry would get 409 and
// report the caller's own blob as `AlreadyExists`.
#[tokio::test]
async fn create_only_put_blob_is_retried_only_when_refused() {
    use fsfast_core::{WriteMode, WriteOptions};
    use parking_lot::Mutex;
    for (status, code, refused) in [
        (500u16, "InternalError", false),
        (500, "OperationTimedOut", false),
        (503, "ServerBusy", true),
    ] {
        // (blobs created, Put Blob requests seen)
        let state = Arc::new(Mutex::new((0u32, 0u32)));
        let st = state.clone();
        let mock = Mock::start(move |s| {
            if s.method != "PUT" || s.path != "/acct/c/lock" {
                return Reply::azure_error(404, "BlobNotFound");
            }
            assert_eq!(s.header("if-none-match"), Some("*"));
            let mut g = st.lock();
            g.1 += 1;
            if g.1 == 1 && refused {
                return Reply::azure_error(status, code).header("retry-after", "0");
            }
            if g.0 > 0 {
                return Reply::azure_error(409, "BlobAlreadyExists");
            }
            g.0 += 1;
            if g.1 == 1 {
                // Created, but the caller is told it failed.
                return Reply::azure_error(status, code);
            }
            Reply::new(201).header("etag", "\"0x1\"")
        })
        .await;
        let fs = fs(&mock, &[]);
        let opts = WriteOptions::default().with_mode(WriteMode::CreateNew);
        let r = fs
            .pipe_file("c/lock", bytes::Bytes::from_static(b"z"), &opts)
            .await;
        let (created, requests) = *state.lock();
        assert_eq!(created, 1, "{code}");
        if refused {
            r.unwrap_or_else(|e| panic!("{code}: {e}"));
            assert_eq!(requests, 2, "{code}");
        } else {
            let e = r.expect_err("the outcome is unknown");
            assert_ne!(e.kind(), ErrorKind::AlreadyExists, "{code}: {e}");
            assert!(!e.is_retryable(), "{code}: {e}");
            assert!(e.to_string().contains("unknown"), "{code}: {e}");
            assert_eq!(requests, 1, "{code}");
        }
    }
}
