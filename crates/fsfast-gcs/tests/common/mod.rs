//! Shared helpers for the integration tests against fake-gcs-server
//! (gated on `FSFAST_TEST_GCS_ENDPOINT`, see each test file).

#![allow(dead_code)]

pub mod mock;

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use fsfast_core::{FileSystem, FindOptions, Options, Value};
use fsfast_gcs::{GCSFileSystem, GcsEnv};

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

/// An existing bucket of the real service (`FSFAST_TEST_GCS_BUCKET`), in
/// which every test works below a prefix of its own. The access token comes
/// from `FSFAST_TEST_GCS_TOKEN` (a short-lived one, e.g. of an impersonated
/// service account); it needs no right to create buckets, so the parts of
/// the tests about buckets themselves are left out.
pub fn real_bucket() -> Option<String> {
    env("FSFAST_TEST_GCS_BUCKET")
}

/// The service to test: the emulator of `scripts/test-services.sh env`, or
/// the real one.
pub fn endpoint() -> Option<String> {
    match real_bucket() {
        Some(_) => Some("https://storage.googleapis.com".into()),
        None => env("FSFAST_TEST_GCS_ENDPOINT"),
    }
}

pub fn skip(what: &str) {
    eprintln!(
        "skipping {what}: set FSFAST_TEST_GCS_ENDPOINT (eval \"$(scripts/test-services.sh env)\")"
    );
}

pub fn options(endpoint: &str, extra: &[(&str, Value)]) -> Options {
    let mut o = Options::new();
    o.insert("endpoint_url".into(), Value::from(endpoint));
    if real_bucket().is_some() {
        let token = env("FSFAST_TEST_GCS_TOKEN").expect("FSFAST_TEST_GCS_TOKEN for the bucket");
        o.insert("token".into(), Value::from(token));
    } else {
        o.insert("token".into(), Value::from("anon"));
        o.insert("project".into(), Value::from("test-project"));
    }
    for (k, v) in extra {
        o.insert((*k).into(), v.clone());
    }
    o
}

/// An anonymous filesystem on the emulator, isolated from the process
/// environment (so a developer's gcloud credentials do not interfere).
pub fn filesystem(endpoint: &str, extra: &[(&str, Value)]) -> GCSFileSystem {
    GCSFileSystem::from_options_with_env(
        options(endpoint, extra),
        GcsEnv::from_pairs([("NO_GCE_CHECK", "true")]),
    )
    .expect("valid options")
}

/// A bucket name unique to this process and call.
pub fn unique_bucket(tag: &str) -> String {
    static N: AtomicU64 = AtomicU64::new(0);
    let t = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis();
    format!(
        "fsfast-{tag}-{}-{}-{}",
        std::process::id(),
        t % 1_000_000_000,
        N.fetch_add(1, Ordering::Relaxed)
    )
}

/// An empty place for one test: a new bucket, or a prefix in the real one.
pub async fn new_root(fs: &GCSFileSystem, tag: &str) -> String {
    let name = unique_bucket(tag);
    if let Some(bucket) = real_bucket() {
        return format!("{bucket}/{name}");
    }
    fs.mkdir(&name, true).await.unwrap();
    name
}

/// Whether `root` is a bucket made for the test, not a prefix in one.
pub fn is_bucket(root: &str) -> bool {
    !root.contains('/')
}

/// Delete everything in `bucket` and the bucket itself.
pub async fn destroy_bucket(fs: &GCSFileSystem, bucket: &str) {
    if let Ok(all) = fs.find(bucket, &FindOptions::default()).await {
        let names: Vec<String> = all.into_iter().map(|i| i.name).collect();
        for r in fs.rm_files(&names).await {
            if let Err(e) = r {
                eprintln!("cleanup of {bucket}: {e}");
            }
        }
    }
    if is_bucket(bucket)
        && let Err(e) = fs.rmdir(bucket).await
    {
        eprintln!("cleanup: rmdir({bucket}): {e}");
    }
}
