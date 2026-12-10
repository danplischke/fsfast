//! Live Samba run that records the connection layer's TLA+ trace events.
//!
//! Gated on `FSFAST_TEST_SMB_HOST` (the live test services) *and*
//! `FSFAST_TLA_TRACE` (the JSON-lines output file): without both it prints a
//! skip message and passes. `specs/tla/trace/check_traces.py --live` sets
//! both, then checks every recorded connection against
//! `specs/tla/TraceSmbConnection.tla` (docs/verification/tla.md).
//!
//! The run uses a current-thread runtime so that the order of the logged
//! events is the order in which the credit state changed.

mod common;
#[path = "common/tla_trace.rs"]
mod tla_trace;

use bytes::Bytes;
use fsfast_core::{ByteRange, FileSystem, ReadOptions, Value, WriteOptions};

#[tokio::test(flavor = "current_thread")]
async fn live_samba_trace() {
    let Some(env) = common::env() else { return };
    if std::env::var_os(tla_trace::ENV).is_none() {
        eprintln!(
            "skipping live TLA+ trace run: {} is not set",
            tla_trace::ENV
        );
        return;
    }
    assert!(tla_trace::install_from_env(), "trace subscriber installed");
    for share in [env.share.clone(), env.enc_share.clone()] {
        // One connection so every operation shares one credit window, and a
        // small credit target so that the window and multi-credit charges
        // (1 MiB reads/writes charge 16) actually constrain the run.
        let fs = env.fs(&[
            ("connections", Value::Int(1)),
            ("max_credits", Value::Int(64)),
        ]);
        let root = format!("/{share}/{}", common::unique("tla"));
        fs.mkdir(&root, true).await.expect("mkdir");
        let big = common::pattern(3 << 20, 7);
        let path = format!("{root}/big.bin");
        fs.pipe_file(&path, big.clone(), &WriteOptions::default())
            .await
            .expect("pipe big");
        // Concurrent whole-file and ranged reads on the shared window.
        let reads = futures::future::join_all((0..4u64).map(|i| {
            let fs = &fs;
            let path = &path;
            async move {
                fs.cat_file(
                    path,
                    ByteRange::Bounded {
                        start: i << 18,
                        end: (i << 18) + (1 << 20),
                    },
                )
                .await
            }
        }))
        .await;
        for (i, r) in reads.into_iter().enumerate() {
            let want = big.slice((i << 18)..(i << 18) + (1 << 20));
            assert_eq!(r.expect("ranged read"), want);
        }
        assert_eq!(fs.cat_file(&path, ByteRange::Full).await.unwrap(), big);
        // Small files, listing, handles opened and dropped without close.
        for i in 0..6 {
            fs.pipe_file(
                &format!("{root}/s{i}"),
                Bytes::from(vec![i as u8; 100]),
                &WriteOptions::default(),
            )
            .await
            .expect("pipe small");
        }
        assert_eq!(fs.ls(&root).await.unwrap().len(), 7);
        for i in 0..3 {
            let h = fs
                .open_read(&format!("{root}/s{i}"), &ReadOptions::default())
                .await
                .expect("open");
            drop(h); // CLOSE in the background (close_detached)
        }
        // A cancelled read: drop the future after its first poll.
        {
            let fut = fs.cat_file(&path, ByteRange::Full);
            let _ = tokio::time::timeout(std::time::Duration::from_millis(1), fut).await;
        }
        common::cleanup(&fs, &root).await;
        fs.close().await.expect("close");
    }
}
