//! Regression test for F-p1-004 (docs/dst/findings.md): the default
//! `FileSystem::get_file` documents "a partially written local file is
//! removed on failure", and a cancelled call (the future dropped mid-download,
//! as a Python `KeyboardInterrupt` or an asyncio cancellation does) is a
//! failed call to the caller. Before the fix only the `Err` path removed the
//! file; dropping the future left a truncated download behind.
//!
//! DST reproducer: `dst replay --world core-strict --seed 0x160`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use bytes::Bytes;
use fsfast_core::{
    Capabilities, Error, FileInfo, FileSystem, IoHints, ReadHandle, ReadOptions, Result,
    WriteHandle, WriteOptions, async_trait,
};
use tokio::sync::Notify;

const CHUNK: usize = 4;
const SIZE: u64 = 3 * CHUNK as u64;

/// A remote file whose first chunk arrives at once and whose later chunks
/// never arrive (they signal `stalled` and pend forever), so `get_file`
/// writes a partial local file and then waits until it is dropped.
#[derive(Debug)]
struct StallingHandle {
    info: FileInfo,
    stalled: Arc<Notify>,
}

#[async_trait]
impl ReadHandle for StallingHandle {
    fn info(&self) -> &FileInfo {
        &self.info
    }

    fn io_hints(&self) -> IoHints {
        IoHints {
            request_size: CHUNK,
            max_concurrency: 1,
            ..IoHints::default()
        }
    }

    async fn read_at(&self, offset: u64, len: usize) -> Result<Bytes> {
        if offset == 0 {
            return Ok(Bytes::from(vec![b'x'; len]));
        }
        self.stalled.notify_one();
        std::future::pending().await
    }
}

#[derive(Debug, Default)]
struct StallingFs {
    stalled: Arc<Notify>,
}

#[async_trait]
impl FileSystem for StallingFs {
    fn protocols(&self) -> &'static [&'static str] {
        &["stall"]
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::default()
    }

    async fn info(&self, path: &str) -> Result<FileInfo> {
        Ok(FileInfo::file(path, SIZE))
    }

    async fn ls(&self, path: &str) -> Result<Vec<FileInfo>> {
        Err(Error::unsupported(format!("ls {path}")))
    }

    async fn open_read(&self, path: &str, _opts: &ReadOptions) -> Result<Arc<dyn ReadHandle>> {
        Ok(Arc::new(StallingHandle {
            info: FileInfo::file(path, SIZE),
            stalled: self.stalled.clone(),
        }))
    }

    async fn open_write(&self, path: &str, _opts: &WriteOptions) -> Result<Box<dyn WriteHandle>> {
        Err(Error::unsupported(format!("open_write {path}")))
    }

    async fn rm_file(&self, path: &str) -> Result<()> {
        Err(Error::unsupported(format!("rm_file {path}")))
    }

    async fn mkdir(&self, path: &str, _create_parents: bool) -> Result<()> {
        Err(Error::unsupported(format!("mkdir {path}")))
    }

    async fn rmdir(&self, path: &str) -> Result<()> {
        Err(Error::unsupported(format!("rmdir {path}")))
    }
}

/// A fresh scratch directory for one test (no `tempfile` dependency in core).
fn scratch_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "fsfast-core-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    #[allow(clippy::disallowed_methods)] // test scaffolding on the real disk
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[allow(clippy::disallowed_methods)] // test scaffolding on the real disk
fn cleanup(dir: &Path) {
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn cancelled_get_file_removes_partial_local_file() {
    let dir = scratch_dir("get-file-cancel");
    let local = dir.join("download.bin");
    let fs = StallingFs::default();
    let stalled = fs.stalled.clone();

    {
        let get = fs.get_file("/remote/file", &local);
        tokio::pin!(get);
        tokio::select! {
            r = &mut get => panic!("get_file finished although the remote stalls: {r:?}"),
            // The first chunk has been written (max_concurrency 1: chunk 2 is
            // requested only after chunk 1 is in the local file).
            _ = stalled.notified() => {}
        }
        // The partial download exists while the call is in flight ...
        assert!(local.exists(), "get_file did not create {local:?}");
        // ... and the future is dropped here, as a cancelled call is.
    }

    let left = local.exists();
    cleanup(&dir);
    assert!(
        !left,
        "a cancelled get_file left a truncated local file behind (F-p1-004)"
    );
}

/// A cancelled call must not delete a file it never opened: cancelling while
/// the remote `open_read` is still pending leaves an existing local file
/// alone.
#[tokio::test]
async fn get_file_cancelled_before_create_keeps_existing_file() {
    #[derive(Debug, Default)]
    struct NeverOpens;

    #[async_trait]
    impl FileSystem for NeverOpens {
        fn protocols(&self) -> &'static [&'static str] {
            &["never"]
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities::default()
        }
        async fn info(&self, path: &str) -> Result<FileInfo> {
            Ok(FileInfo::file(path, SIZE))
        }
        async fn ls(&self, path: &str) -> Result<Vec<FileInfo>> {
            Err(Error::unsupported(format!("ls {path}")))
        }
        async fn open_read(&self, _path: &str, _opts: &ReadOptions) -> Result<Arc<dyn ReadHandle>> {
            std::future::pending().await
        }
        async fn open_write(&self, path: &str, _o: &WriteOptions) -> Result<Box<dyn WriteHandle>> {
            Err(Error::unsupported(format!("open_write {path}")))
        }
        async fn rm_file(&self, path: &str) -> Result<()> {
            Err(Error::unsupported(format!("rm_file {path}")))
        }
        async fn mkdir(&self, path: &str, _p: bool) -> Result<()> {
            Err(Error::unsupported(format!("mkdir {path}")))
        }
        async fn rmdir(&self, path: &str) -> Result<()> {
            Err(Error::unsupported(format!("rmdir {path}")))
        }
    }

    let dir = scratch_dir("get-file-cancel-early");
    let local = dir.join("keep.bin");
    #[allow(clippy::disallowed_methods)] // test scaffolding on the real disk
    std::fs::write(&local, b"precious").unwrap();

    let fs = NeverOpens;
    let r = tokio::time::timeout(
        std::time::Duration::from_millis(20),
        fs.get_file("/remote/file", &local),
    )
    .await;
    assert!(
        r.is_err(),
        "open_read never completes, so the call must time out"
    );

    #[allow(clippy::disallowed_methods)] // test scaffolding on the real disk
    let kept = std::fs::read(&local).ok();
    cleanup(&dir);
    assert_eq!(kept.as_deref(), Some(&b"precious"[..]));
}
