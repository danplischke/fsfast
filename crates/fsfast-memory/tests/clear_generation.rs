//! Regression: `clear()` must not reset the store's generation counter, or a
//! write handle opened before the clear matches a file created after it and
//! its abort/commit clobbers that unrelated file.

use bytes::Bytes;
use fsfast_core::{ByteRange, FileSystem, WriteOptions};
use fsfast_memory::MemoryFileSystem;

#[tokio::test]
async fn stale_writer_after_clear_does_not_clobber() {
    let fs = MemoryFileSystem::new_isolated();
    let mut old = fs.open_write("/a", &WriteOptions::default()).await.unwrap();
    old.write(Bytes::from_static(b"OLD")).await.unwrap();
    fs.clear();
    fs.pipe_file("/a", Bytes::from_static(b"NEW"), &WriteOptions::default())
        .await
        .unwrap();
    old.abort().await.unwrap();
    assert_eq!(
        fs.cat_file("/a", ByteRange::Full).await.unwrap(),
        Bytes::from_static(b"NEW")
    );
}
