//! Lost responses ("error after effect", DST_PLAN sections 4.5 and 7)
//! against the in-process test server (common/mod.rs, `Shared::lose`): the
//! server applies the request, then the response is lost (connection
//! dropped before or in the middle of the response) or replaced by a 500.
//! The server has ground truth, so the tests check that a retried upload
//! stores the bytes once, that requests which must not be retried
//! (create-only, POST) are sent once and fail, and that reads never return
//! short data as success.

mod common;

use bytes::Bytes;
use common::{BLOB_LEN, Lose, TestServer, blob, start};
use fsfast_core::{ByteRange, ErrorKind, FileSystem, Options, Value, WriteMode, WriteOptions};
use fsfast_http::HttpFileSystem;

const LOSE: [Lose; 3] = [Lose::BeforeResponse, Lose::MidBody, Lose::ServerError];

fn fs() -> HttpFileSystem {
    let mut o = Options::new();
    o.insert("max_retries".into(), Value::Int(3));
    o.insert("retry_base_delay".into(), Value::Float(0.01));
    HttpFileSystem::from_options(o).unwrap()
}

fn lose(s: &TestServer, path: &str, how: Lose) {
    s.state
        .lose
        .lock()
        .entry(path.to_owned())
        .or_default()
        .push(how);
}

fn assert_fired(s: &TestServer) {
    let l = s.state.lose.lock();
    assert!(
        l.values().all(Vec::is_empty),
        "faults that never fired: {l:?}"
    );
}

/// `pipe_file` is a PUT with a replayable body: retried after a lost
/// response, it stores the same bytes again (idempotent) and succeeds.
#[tokio::test]
async fn lost_put_response_is_retried_idempotently() {
    let s = start().await;
    let fs = fs();
    for (i, how) in LOSE.into_iter().enumerate() {
        let path = format!("/upload/put{i}");
        lose(&s, &path, how);
        fs.pipe_file(
            &s.url(&path),
            Bytes::from_static(b"payload"),
            &WriteOptions::default(),
        )
        .await
        .unwrap_or_else(|e| panic!("{how:?}: {e}"));
        assert_eq!(&s.state.uploads.lock()[&path].1[..], b"payload");
        let n = s.state.requests(&path).len();
        // A response cut mid-body after a 2xx status line is already a
        // success; the others are retried once.
        let want = if how == Lose::MidBody { 1..=2 } else { 2..=2 };
        assert!(want.contains(&n), "{how:?}: {n} requests");
    }
    assert_fired(&s);
}

/// Create-only uploads are never retried (a retry would meet our own file
/// and report `AlreadyExists`): a lost response is reported as an error
/// although the file was stored. This is the unavoidable ambiguity of a
/// conditional request without an idempotency key (DST_PLAN section 14
/// decision 3); the request must have been sent exactly once.
#[tokio::test]
async fn lost_create_only_response_is_sent_once() {
    let s = start().await;
    let fs = fs();
    let xb = WriteOptions::default().with_mode(WriteMode::CreateNew);
    for (i, how) in LOSE.into_iter().enumerate() {
        let path = format!("/upload/xb{i}");
        lose(&s, &path, how);
        let r = fs
            .pipe_file(&s.url(&path), Bytes::from_static(b"mine"), &xb)
            .await;
        eprintln!("create-only PUT, {how:?}: {r:?}");
        assert_eq!(s.state.requests(&path).len(), 1, "{how:?}");
        assert_eq!(&s.state.uploads.lock()[&path].1[..], b"mine");
        if let Err(e) = r {
            assert_ne!(e.kind(), ErrorKind::AlreadyExists, "{how:?}: {e}");
        }
    }
    assert_fired(&s);
}

/// `put_file` POSTs by default: not idempotent, so never retried.
#[tokio::test]
async fn lost_post_response_is_sent_once() {
    let s = start().await;
    let fs = fs();
    let dir = tempfile::tempdir().unwrap();
    let local = dir.path().join("f.bin");
    std::fs::write(&local, b"posted").unwrap();
    for (i, how) in LOSE.into_iter().enumerate() {
        let path = format!("/upload/post{i}");
        lose(&s, &path, how);
        let r = fs
            .put_file(&local, &s.url(&path), &WriteOptions::default())
            .await;
        eprintln!("POST put_file, {how:?}: {r:?}");
        assert_eq!(s.state.requests(&path).len(), 1, "{how:?}");
        assert_eq!(&s.state.uploads.lock()[&path].1[..], b"posted");
    }
    assert_fired(&s);
}

/// Reads cut before or in the middle of the body are retried and return
/// exactly the served bytes, never a short buffer as success.
#[tokio::test]
async fn reads_cut_mid_body_return_exact_bytes() {
    let s = start().await;
    let fs = fs();
    let data = blob();
    assert_eq!(data.len(), BLOB_LEN);
    for (i, how) in [Lose::BeforeResponse, Lose::MidBody].into_iter().enumerate() {
        let path = format!("/data/plain/r{i}");
        lose(&s, &path, how);
        let got = fs.cat_file(&s.url(&path), ByteRange::Full).await;
        assert_eq!(got.unwrap(), Bytes::from(data.clone()), "{how:?}");
        lose(&s, &path, how);
        let got = fs
            .cat_file(
                &s.url(&path),
                ByteRange::Bounded {
                    start: 1000,
                    end: 200_000,
                },
            )
            .await
            .unwrap();
        assert_eq!(&got[..], &data[1000..200_000], "{how:?}");
    }
    assert_fired(&s);
}
