//! Regression test for F-p1-006 (docs/dst/findings.md): the default
//! `FileSystem::makedirs(path, exist_ok=true)` checks `info`, gets
//! `NotFound`, then calls `mkdir`. When a concurrent creator makes the
//! directory between those two calls, `mkdir` reports `AlreadyExists` (as
//! fsspec's `MemoryFileSystem.mkdir` does), and before the fix that error
//! reached the caller although `exist_ok` was set and the path is a
//! directory. fsspec's `makedirs` (memory: `try: mkdir ... except
//! FileExistsError: if not exist_ok: raise`; local: `os.makedirs(exist_ok)`)
//! never fails that way.
//!
//! DST reproducer: `dst replay --world core-strict --seed 0x49d`.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use fsfast_core::{
    Capabilities, Error, ErrorKind, FileInfo, FileSystem, ReadHandle, ReadOptions, Result,
    WriteHandle, WriteOptions, async_trait,
};

/// What the concurrent creator leaves at the path.
#[derive(Debug, Clone, Copy)]
enum Winner {
    Directory,
    File,
    /// A directory wins, but the re-check `info` after `mkdir` fails with a
    /// transient `Io` error, so the outcome is unknown.
    DirectoryRecheckFails,
}

/// A filesystem where `path` does not exist at the first `info` call, and a
/// concurrent creator makes it just before our `mkdir` runs: `mkdir` then
/// sees the existing entry and reports `AlreadyExists`, and every later
/// `info` sees what the creator left.
#[derive(Debug)]
struct RacingFs {
    winner: Winner,
    /// 0 = nothing at the path yet; 1 = the concurrent creator has won.
    state: AtomicUsize,
    mkdir_calls: AtomicUsize,
}

impl RacingFs {
    fn new(winner: Winner) -> Self {
        Self {
            winner,
            state: AtomicUsize::new(0),
            mkdir_calls: AtomicUsize::new(0),
        }
    }
}

#[async_trait]
impl FileSystem for RacingFs {
    fn protocols(&self) -> &'static [&'static str] {
        &["race"]
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::default()
    }

    async fn info(&self, path: &str) -> Result<FileInfo> {
        match (self.state.load(Ordering::SeqCst), self.winner) {
            (0, _) => Err(Error::not_found(path)),
            (_, Winner::Directory) => Ok(FileInfo::directory(path)),
            (_, Winner::DirectoryRecheckFails) => Err(Error::new(ErrorKind::Io, "injected")),
            (_, Winner::File) => Ok(FileInfo::file(path, 0)),
        }
    }

    async fn ls(&self, path: &str) -> Result<Vec<FileInfo>> {
        Err(Error::unsupported(format!("ls {path}")))
    }

    async fn open_read(&self, path: &str, _opts: &ReadOptions) -> Result<Arc<dyn ReadHandle>> {
        Err(Error::unsupported(format!("open_read {path}")))
    }

    async fn open_write(&self, path: &str, _opts: &WriteOptions) -> Result<Box<dyn WriteHandle>> {
        Err(Error::unsupported(format!("open_write {path}")))
    }

    async fn rm_file(&self, path: &str) -> Result<()> {
        Err(Error::unsupported(format!("rm_file {path}")))
    }

    async fn mkdir(&self, path: &str, _create_parents: bool) -> Result<()> {
        self.mkdir_calls.fetch_add(1, Ordering::SeqCst);
        // The concurrent creator wins the race right before this call.
        self.state.store(1, Ordering::SeqCst);
        Err(Error::already_exists(path))
    }

    async fn rmdir(&self, path: &str) -> Result<()> {
        Err(Error::unsupported(format!("rmdir {path}")))
    }
}

#[tokio::test]
async fn makedirs_exist_ok_tolerates_concurrent_directory_creation() {
    let fs = RacingFs::new(Winner::Directory);
    let res = fs.makedirs("/a&b", true).await;
    assert_eq!(fs.mkdir_calls.load(Ordering::SeqCst), 1);
    assert!(
        res.is_ok(),
        "makedirs(exist_ok=true) failed although a concurrent mkdir created the directory: {res:?}"
    );
}

#[tokio::test]
async fn makedirs_without_exist_ok_still_reports_concurrent_directory() {
    let fs = RacingFs::new(Winner::Directory);
    let err = fs.makedirs("/a&b", false).await.unwrap_err();
    assert_eq!(err.kind(), ErrorKind::AlreadyExists, "{err:?}");
}

#[tokio::test]
async fn makedirs_exist_ok_still_fails_when_a_concurrent_file_wins() {
    let fs = RacingFs::new(Winner::File);
    let err = fs.makedirs("/a&b", true).await.unwrap_err();
    assert_eq!(err.kind(), ErrorKind::AlreadyExists, "{err:?}");
}

/// DST seed `core-strict 0x655`: the re-check after a lost race fails. The
/// caller must not get `AlreadyExists` (with `exist_ok`, that claims a
/// non-directory is in the way, which nobody established); it gets the
/// re-check's own error, which is retryable.
#[tokio::test]
async fn makedirs_exist_ok_reports_recheck_failure_not_already_exists() {
    let fs = RacingFs::new(Winner::DirectoryRecheckFails);
    let err = fs.makedirs("/a&b", true).await.unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Io, "{err:?}");
}
