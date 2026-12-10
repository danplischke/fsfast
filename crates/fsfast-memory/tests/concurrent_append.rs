//! Regression for F-p1-008: concurrent appenders must not lose data.
//!
//! fsspec's `MemoryFileSystem._open(path, "ab")` returns the one stored
//! `MemoryFile` (after `seek(0, 2)`), so every append handle writes into the
//! same buffer and every append survives. fsfast used to drop the data of
//! every appender but the first to publish, while `close()` returned `Ok`.

use bytes::Bytes;
use fsfast_core::{ByteRange, FileSystem, WriteMode, WriteOptions};
use fsfast_memory::MemoryFileSystem;

fn append() -> WriteOptions {
    WriteOptions {
        mode: WriteMode::Append,
        ..WriteOptions::default()
    }
}

async fn cat(fs: &MemoryFileSystem, p: &str) -> Bytes {
    fs.cat_file(p, ByteRange::Full).await.unwrap()
}

/// The triage reproduction: three "ab" handles closed in order
/// (fsspec: `b"baseABBCCC"`).
#[tokio::test]
async fn concurrent_appenders_keep_every_append() {
    let fs = MemoryFileSystem::new_isolated();
    fs.pipe_file("/x", Bytes::from_static(b"base"), &WriteOptions::default())
        .await
        .unwrap();
    let mut a = fs.open_write("/x", &append()).await.unwrap();
    let mut b = fs.open_write("/x", &append()).await.unwrap();
    let mut c = fs.open_write("/x", &append()).await.unwrap();
    a.write(Bytes::from_static(b"A")).await.unwrap();
    b.write(Bytes::from_static(b"BB")).await.unwrap();
    c.write(Bytes::from_static(b"CCC")).await.unwrap();
    a.close().await.unwrap();
    b.close().await.unwrap();
    c.close().await.unwrap();
    assert_eq!(cat(&fs, "/x").await, Bytes::from_static(b"baseABBCCC"));
}

/// Interleaved flushes: each publish appends only that handle's new bytes at
/// the current end, and later publishes of a handle keep the other handle's
/// data (fsspec, writing on flush: `b"base" a1 b1 a2 b2`).
#[tokio::test]
async fn interleaved_flushing_appenders_keep_every_append() {
    let fs = MemoryFileSystem::new_isolated();
    fs.pipe_file("/y", Bytes::from_static(b"base"), &WriteOptions::default())
        .await
        .unwrap();
    let mut a = fs.open_write("/y", &append()).await.unwrap();
    let mut b = fs.open_write("/y", &append()).await.unwrap();
    a.write(Bytes::from_static(b"a1")).await.unwrap();
    a.flush().await.unwrap();
    b.write(Bytes::from_static(b"b1")).await.unwrap();
    b.flush().await.unwrap();
    a.write(Bytes::from_static(b"a2")).await.unwrap();
    a.flush().await.unwrap();
    b.write(Bytes::from_static(b"b2")).await.unwrap();
    b.close().await.unwrap();
    a.close().await.unwrap();
    assert_eq!(cat(&fs, "/y").await, Bytes::from_static(b"basea1b1a2b2"));
}

/// An appender on a file another handle is still writing ("wb" then "ab":
/// fsspec hands both the same `MemoryFile`) keeps both handles' data.
#[tokio::test]
async fn appender_and_creator_share_the_file() {
    let fs = MemoryFileSystem::new_isolated();
    let mut w = fs.open_write("/z", &WriteOptions::default()).await.unwrap();
    let mut a = fs.open_write("/z", &append()).await.unwrap();
    w.write(Bytes::from_static(b"W")).await.unwrap();
    a.write(Bytes::from_static(b"A")).await.unwrap();
    a.close().await.unwrap();
    w.close().await.unwrap();
    assert_eq!(cat(&fs, "/z").await, Bytes::from_static(b"AW"));
}

/// Replacement still orphans an open appender, as in fsspec (the old
/// `MemoryFile` is no longer in the store): its writes are dropped and the
/// replacement survives.
#[tokio::test]
async fn appender_to_replaced_file_is_orphaned() {
    let fs = MemoryFileSystem::new_isolated();
    fs.pipe_file("/r", Bytes::from_static(b"old"), &WriteOptions::default())
        .await
        .unwrap();
    let mut a = fs.open_write("/r", &append()).await.unwrap();
    a.write(Bytes::from_static(b"A")).await.unwrap();
    fs.pipe_file("/r", Bytes::from_static(b"new"), &WriteOptions::default())
        .await
        .unwrap();
    a.close().await.unwrap();
    assert_eq!(cat(&fs, "/r").await, Bytes::from_static(b"new"));

    // Deleted and recreated: also orphaned.
    let mut a = fs.open_write("/r", &append()).await.unwrap();
    a.write(Bytes::from_static(b"A")).await.unwrap();
    fs.rm_file("/r").await.unwrap();
    fs.pipe_file("/r", Bytes::from_static(b"again"), &WriteOptions::default())
        .await
        .unwrap();
    a.close().await.unwrap();
    assert_eq!(cat(&fs, "/r").await, Bytes::from_static(b"again"));
}

/// Aborting a handle whose writes were merged after another handle's must
/// not roll back or delete the other handle's published data.
#[tokio::test]
async fn abort_after_merge_keeps_other_handles_data() {
    let fs = MemoryFileSystem::new_isolated();
    fs.pipe_file("/m", Bytes::from_static(b"base"), &WriteOptions::default())
        .await
        .unwrap();
    let mut a = fs.open_write("/m", &append()).await.unwrap();
    let mut b = fs.open_write("/m", &append()).await.unwrap();
    b.write(Bytes::from_static(b"B")).await.unwrap();
    b.close().await.unwrap();
    a.write(Bytes::from_static(b"A")).await.unwrap();
    a.flush().await.unwrap();
    assert_eq!(cat(&fs, "/m").await, Bytes::from_static(b"baseBA"));
    a.abort().await.unwrap();
    assert_eq!(cat(&fs, "/m").await, Bytes::from_static(b"baseB"));

    // A creator ("wb") merged after an appender: abort keeps the appender's
    // data instead of removing the file.
    let mut w = fs.open_write("/n", &WriteOptions::default()).await.unwrap();
    let mut a = fs.open_write("/n", &append()).await.unwrap();
    a.write(Bytes::from_static(b"A")).await.unwrap();
    a.close().await.unwrap();
    w.write(Bytes::from_static(b"W")).await.unwrap();
    w.flush().await.unwrap();
    w.abort().await.unwrap();
    assert_eq!(cat(&fs, "/n").await, Bytes::from_static(b"A"));
}
