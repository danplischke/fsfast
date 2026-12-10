//! F-a0-004: SMB READ and WRITE replies feed the per-request signals of
//! `Stats::record` (payload bytes, TTFB, size buckets), not only the request
//! count. Gated on `FSFAST_TEST_SMB_HOST`.

mod common;

use bytes::Bytes;
use fsfast_core::{ByteRange, FileSystem, ReadOptions, WriteOptions};
use fsfast_engine::{OpKind, SizeBucket};

fn bucket_count(s: &fsfast_engine::StatsSnapshot, op: OpKind) -> u64 {
    [
        SizeBucket::Lt64k,
        SizeBucket::K64M1,
        SizeBucket::M1M8,
        SizeBucket::M8M64,
        SizeBucket::Ge64m,
    ]
    .into_iter()
    .filter_map(|b| s.size_bucket(op, b).map(|x| x.count))
    .sum()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn f_a0_004_smb_reads_and_writes_record_bytes_ttfb_and_size_buckets() {
    let Some(env) = common::env() else { return };
    let fs = env.fs(&[]);
    let root = format!("/{}/{}", env.share, common::unique("statsig"));
    fs.mkdir(&root, true).await.unwrap();
    let f = format!("{root}/six");
    let data: Bytes = common::pattern(6 << 20, 3);

    fs.stats().reset();
    fs.pipe_file(&f, data.clone(), &WriteOptions::default())
        .await
        .unwrap();
    let s = fs.stats().snapshot();
    assert!(
        s.bytes_for(OpKind::Write) >= data.len() as u64,
        "write bytes: {s:?}"
    );
    assert!(s.ttfb(OpKind::Write).count > 0, "write ttfb: {s:?}");
    assert!(bucket_count(&s, OpKind::Write) > 0, "write buckets: {s:?}");

    // Whole-file read (pipelined READs) and a ranged handle read.
    fs.stats().reset();
    assert_eq!(fs.cat_file(&f, ByteRange::Full).await.unwrap(), data);
    let h = fs.open_read(&f, &ReadOptions::default()).await.unwrap();
    assert_eq!(h.read_at(1000, 4096).await.unwrap(), data.slice(1000..5096));
    let s = fs.stats().snapshot();
    assert!(
        s.bytes_for(OpKind::Read) >= data.len() as u64 + 4096,
        "read bytes: {s:?}"
    );
    assert!(s.ttfb(OpKind::Read).count > 0, "read ttfb: {s:?}");
    assert!(bucket_count(&s, OpKind::Read) > 0, "read buckets: {s:?}");
    drop(h);

    common::cleanup(&fs, &root).await;
    fs.close().await.unwrap();
}
