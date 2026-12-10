//! `DefaultsFs`: a front end that implements only the required
//! [`FileSystem`] methods, so that every provided method runs the default
//! body of `crates/fsfast-core/src/fs.rs` (docs/DST_PLAN.md section 8.1:
//! "drive the default method bodies").
//!
//! A backend that overrides a default (as `fsfast-memory` overrides
//! almost all of them) hides it from simulation. Wrapping the backend
//! (normally a Phase 1 [`crate::simfs::SimFs`]) in `DefaultsFs` puts core's
//! `exists`, `cat_file`, `cat_ranges`, `pipe_file`, `rm_files`, `makedirs`,
//! `cp_file`, `mv_file`, `put_file`, `get_file`, `touch` and `find` (and,
//! through the handle wrappers, `read_ranges`) under the simulator, on
//! top of the faults the wrapper below injects into the primitives they
//! call.
//!
//! [`ProbedLocalIo`] does the same for the local disk: it forwards to the
//! world's [`MemLocalIo`] and opens an await-point probe around every
//! local primitive, so the cancellation report can name the local await
//! points of `put_file` and `get_file`.

use std::io;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use fsfast_core::localio::{LocalFile, LocalIo, MemLocalIo, Metadata, OpenOptions};
use fsfast_core::{
    Capabilities, FileInfo, FileSystem, IoHints, ReadHandle, ReadOptions, Result, WriteHandle,
    WriteOptions,
};
use tokio::io::{AsyncRead, AsyncSeek, AsyncWrite, ReadBuf};

use crate::cover::Cover;

/// Forwards the required methods to `F`; every provided method is core's
/// default body.
#[derive(Debug)]
pub struct DefaultsFs<F> {
    inner: Arc<F>,
}

impl<F: FileSystem> DefaultsFs<F> {
    /// A defaults-only front end on `inner`.
    pub fn new(inner: Arc<F>) -> Self {
        DefaultsFs { inner }
    }

    /// The wrapped filesystem.
    pub fn inner(&self) -> &Arc<F> {
        &self.inner
    }
}

#[fsfast_core::async_trait]
impl<F: FileSystem> FileSystem for DefaultsFs<F> {
    fn protocols(&self) -> &'static [&'static str] {
        self.inner.protocols()
    }

    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }

    fn io_hints(&self) -> IoHints {
        self.inner.io_hints()
    }

    async fn info(&self, path: &str) -> Result<FileInfo> {
        self.inner.info(path).await
    }

    async fn ls(&self, path: &str) -> Result<Vec<FileInfo>> {
        self.inner.ls(path).await
    }

    async fn open_read(&self, path: &str, opts: &ReadOptions) -> Result<Arc<dyn ReadHandle>> {
        self.inner.open_read(path, opts).await
    }

    async fn open_write(&self, path: &str, opts: &WriteOptions) -> Result<Box<dyn WriteHandle>> {
        self.inner.open_write(path, opts).await
    }

    async fn rm_file(&self, path: &str) -> Result<()> {
        self.inner.rm_file(path).await
    }

    async fn mkdir(&self, path: &str, create_parents: bool) -> Result<()> {
        self.inner.mkdir(path, create_parents).await
    }

    async fn rmdir(&self, path: &str) -> Result<()> {
        self.inner.rmdir(path).await
    }
}

/// The world's local disk with an await-point probe around every
/// primitive (see the module docs).
#[derive(Debug, Clone)]
pub struct ProbedLocalIo {
    disk: MemLocalIo,
    cover: Arc<Cover>,
}

impl ProbedLocalIo {
    /// Probe `disk`'s primitives with `cover`.
    pub fn new(disk: MemLocalIo, cover: Arc<Cover>) -> Self {
        ProbedLocalIo { disk, cover }
    }

    /// Route this thread's local-disk seam to a probed view of the world's
    /// disk for the rest of the world. The world thread exits when the
    /// world ends, so the hook is never uninstalled (the guard is leaked
    /// on purpose; the world's own guard restores the slot at the end).
    pub fn install_for_world(self) {
        let guard = fsfast_core::localio::install(Arc::new(self));
        std::mem::forget(guard);
    }
}

#[fsfast_core::async_trait]
impl LocalIo for ProbedLocalIo {
    async fn open(&self, path: &Path, opts: &OpenOptions) -> io::Result<Box<dyn LocalFile>> {
        let p = self.cover.probe("local:open");
        let f = self.disk.open(path, opts).await;
        p.done();
        let f = f?;
        Ok(Box::new(ProbedFile {
            inner: f,
            cover: self.cover.clone(),
        }))
    }

    async fn metadata(&self, path: &Path) -> io::Result<Metadata> {
        let p = self.cover.probe("local:metadata");
        let r = self.disk.metadata(path).await;
        p.done();
        r
    }

    async fn remove_file(&self, path: &Path) -> io::Result<()> {
        let p = self.cover.probe("local:remove");
        let r = self.disk.remove_file(path).await;
        p.done();
        r
    }

    async fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        let p = self.cover.probe("local:rename");
        let r = self.disk.rename(from, to).await;
        p.done();
        r
    }

    async fn create_dir_all(&self, path: &Path) -> io::Result<()> {
        let p = self.cover.probe("local:mkdir");
        let r = self.disk.create_dir_all(path).await;
        p.done();
        r
    }

    fn read_sync(&self, path: &Path) -> io::Result<Vec<u8>> {
        self.disk.read_sync(path)
    }

    fn metadata_sync(&self, path: &Path) -> io::Result<Metadata> {
        self.disk.metadata_sync(path)
    }
}

/// An open local file whose pending reads, writes and flushes are visible
/// to the cancellation report.
#[derive(Debug)]
struct ProbedFile {
    inner: Box<dyn LocalFile>,
    cover: Arc<Cover>,
}

impl ProbedFile {
    fn track<T>(&self, label: &'static str, p: Poll<T>) -> Poll<T> {
        self.cover.set_pending(label, p.is_pending());
        p
    }
}

#[fsfast_core::async_trait]
impl LocalFile for ProbedFile {
    async fn metadata(&self) -> io::Result<Metadata> {
        self.inner.metadata().await
    }

    async fn set_len(&self, len: u64) -> io::Result<()> {
        self.inner.set_len(len).await
    }

    async fn sync_all(&self) -> io::Result<()> {
        self.inner.sync_all().await
    }
}

impl AsyncRead for ProbedFile {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let p = Pin::new(&mut *self.inner).poll_read(cx, buf);
        self.track("local:read", p)
    }
}

impl AsyncWrite for ProbedFile {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let p = Pin::new(&mut *self.inner).poll_write(cx, buf);
        self.track("local:write", p)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let p = Pin::new(&mut *self.inner).poll_flush(cx);
        self.track("local:flush", p)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let p = Pin::new(&mut *self.inner).poll_shutdown(cx);
        self.track("local:flush", p)
    }
}

impl AsyncSeek for ProbedFile {
    fn start_seek(mut self: Pin<&mut Self>, position: io::SeekFrom) -> io::Result<()> {
        Pin::new(&mut *self.inner).start_seek(position)
    }

    fn poll_complete(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<u64>> {
        Pin::new(&mut *self.inner).poll_complete(cx)
    }
}
