//! The fsfast-testkit conformance suite against fake-gcs-server, in a fresh
//! bucket. With `FSFAST_TEST_GCS_BUCKET` set, the same tests run in that
//! bucket of the real service (`docs/dev/real-cloud-tests.md`).
//!
//! Gated on `FSFAST_TEST_GCS_ENDPOINT` (`eval "$(scripts/test-services.sh env)"`).

mod common;

use std::sync::Arc;

use common::{destroy_bucket, endpoint, filesystem, new_root, skip};
use fsfast_core::FileSystem;
use fsfast_testkit::{SuiteConfig, assert_suite};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn conformance_suite() {
    let Some(ep) = endpoint() else {
        return skip("conformance_suite");
    };
    let fs = filesystem(&ep, &[]);
    let bucket = new_root(&fs, "conf").await;
    let dynfs: Arc<dyn FileSystem> = Arc::new(fs.clone());
    let report = assert_suite(
        dynfs,
        &format!("{bucket}/suite"),
        SuiteConfig::default().parallelism(4),
    )
    .await;
    eprintln!("{report}");
    destroy_bucket(&fs, &bucket).await;
}
