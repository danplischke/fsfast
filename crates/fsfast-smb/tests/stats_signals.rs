//! F-a0-004: SMB READ and WRITE replies feed the per-request signals of
//! `Stats::record` (payload bytes, TTFB, size buckets), not only the request
//! count. Gated on `FSFAST_TEST_SMB_HOST`.

mod common;

use bytes::Bytes;
use fsfast_core::{ByteRange, FileSystem, ReadOptions, WriteMode, WriteOptions};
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

/// F-a0-014: `stats().bytes_written` counts each payload byte once, whether
/// `pipe_file` writes inline (one compound), through a write handle (payload
/// above the inline limit) or appends; the old code added the length again
/// after the handle path had already counted every WRITE.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn f_a0_014_pipe_file_counts_bytes_written_once() {
    let Some(env) = common::env() else { return };
    let fs = env.fs(&[]);
    let root = format!("/{}/{}", env.share, common::unique("byteswr"));
    fs.mkdir(&root, true).await.unwrap();

    let cases: [(&str, usize, WriteMode); 3] = [
        ("inline", 1000, WriteMode::Overwrite),
        ("handle", 6 << 20, WriteMode::Overwrite),
        ("append", 3 << 20, WriteMode::Append),
    ];
    for (name, len, mode) in cases {
        let f = format!("{root}/{name}");
        let data: Bytes = common::pattern(len, 5);
        fs.stats().reset();
        fs.pipe_file(&f, data.clone(), &WriteOptions::default().with_mode(mode))
            .await
            .unwrap();
        let s = fs.stats().snapshot();
        assert_eq!(s.bytes_written, len as u64, "{name}: {s:?}");
        assert_eq!(fs.cat_file(&f, ByteRange::Full).await.unwrap(), data);
    }

    common::cleanup(&fs, &root).await;
    fs.close().await.unwrap();
}

/// Metadata operations (the sweep's W5/W5d/W6: `info`, `exists`, `ls`,
/// `find`) record a per-op time to first byte, so the sweep's network
/// check has a value for them; a missing path's reply counts too. The TTFB
/// never exceeds the operation's latency.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn metadata_ops_record_ttfb() {
    let Some(env) = common::env() else { return };
    let fs = env.fs(&[]);
    let root = format!("/{}/{}", env.share, common::unique("mdttfb"));
    fs.mkdir(&root, true).await.unwrap();
    fs.pipe_file(
        &format!("{root}/a"),
        Bytes::from_static(b"x"),
        &WriteOptions::default(),
    )
    .await
    .unwrap();

    fs.stats().reset();
    fs.info(&format!("{root}/a")).await.unwrap();
    assert!(!fs.exists(&format!("{root}/missing")).await.unwrap());
    assert_eq!(fs.ls(&root).await.unwrap().len(), 1);
    let s = fs.stats().snapshot();
    for (op, n) in [(OpKind::Info, 2), (OpKind::List, 1)] {
        let t = s.ttfb(op);
        let l = s.latency(op);
        assert_eq!(t.count, n, "{op:?} ttfb: {s:?}");
        assert_eq!(l.count, n, "{op:?} latency: {s:?}");
        assert!(
            t.min_us > 0 && t.max_us <= l.max_us,
            "{op:?}: {t:?} vs {l:?}"
        );
    }
    assert_eq!(s.requests, 3, "{s:?}");

    common::cleanup(&fs, &root).await;
    fs.close().await.unwrap();
}
