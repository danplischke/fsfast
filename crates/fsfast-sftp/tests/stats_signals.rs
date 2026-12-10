//! F-a0-004: SFTP reads and WRITE replies feed the per-request signals of
//! `Stats::record` (payload bytes, size buckets), not only the request
//! count. Gated on `FSFAST_TEST_SFTP_HOST`.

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
async fn f_a0_004_sftp_reads_and_writes_record_bytes_and_size_buckets() {
    let Some(env) = common::env() else { return };
    let fs = env.fs(&[]);
    let dir = env.dir("statsig");
    fs.mkdir(&dir, true).await.unwrap();
    let f = format!("{dir}/six");
    let data = Bytes::from(
        (0..6usize << 20)
            .map(|i| (i % 251) as u8)
            .collect::<Vec<u8>>(),
    );

    fs.stats().reset();
    fs.pipe_file(&f, data.clone(), &WriteOptions::default())
        .await
        .unwrap();
    let s = fs.stats().snapshot();
    assert!(
        s.bytes_for(OpKind::Write) >= data.len() as u64,
        "write bytes: {s:?}"
    );
    assert!(bucket_count(&s, OpKind::Write) > 0, "write buckets: {s:?}");

    // cat_file, a handle read_at and get_file each record their payload.
    fs.stats().reset();
    assert_eq!(fs.cat_file(&f, ByteRange::Full).await.unwrap(), data);
    let s = fs.stats().snapshot();
    assert!(
        s.bytes_for(OpKind::Read) >= data.len() as u64,
        "cat_file bytes: {s:?}"
    );
    assert!(
        bucket_count(&s, OpKind::Read) > 0,
        "cat_file buckets: {s:?}"
    );

    fs.stats().reset();
    let h = fs.open_read(&f, &ReadOptions::default()).await.unwrap();
    assert_eq!(h.read_at(1000, 4096).await.unwrap(), data.slice(1000..5096));
    drop(h);
    let s = fs.stats().snapshot();
    assert_eq!(s.bytes_for(OpKind::Read), 4096, "read_at bytes: {s:?}");

    fs.stats().reset();
    let local = std::env::temp_dir().join(common::unique("statsig-get"));
    fs.get_file(&f, &local).await.unwrap();
    let _ = std::fs::remove_file(&local);
    let s = fs.stats().snapshot();
    assert_eq!(
        s.bytes_for(OpKind::Read),
        data.len() as u64,
        "get_file bytes: {s:?}"
    );

    common::rm_tree(&fs, &dir).await;
}
