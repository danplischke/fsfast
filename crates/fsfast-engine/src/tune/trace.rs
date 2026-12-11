//! Workload traces (ADR-0004 §8): a schema for recording what a program
//! asked of a filesystem, and a transparent [`FileSystem`] decorator that
//! records it.
//!
//! A trace is JSON lines, one [`TraceLine`] each: a header, one event per
//! call or handle operation, the sizes of the files seen, optionally the
//! real path names, and an end marker. **No payload bytes are ever
//! recorded.** Paths are replaced by ordinals in order of first
//! appearance (deterministic, and reveal nothing without `keep_paths`);
//! tokio task ids are replaced by ordinals the same way. Time is measured
//! from the start of the recording on tokio's clock (virtual under
//! simulation); the header's wall-clock start comes from the clock seam.
//!
//! Users: `fsf --record` (fsfast-cli), and from A4 the `fsf tune` replay
//! and the fsfast-sim workload driver. Readers must ignore unknown fields
//! and unknown `op` values; a changed meaning bumps [`TRACE_SCHEMA`].
//! Compression belongs to whoever owns the file.

use std::collections::BTreeMap;
use std::fmt;
use std::io::Write;
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use fsfast_core::{
    ByteRange, Capabilities, FileInfo, FileSystem, FindOptions, IoHints, ReadHandle, ReadOptions,
    Result, WriteHandle, WriteOptions,
};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

/// Version of the trace format.
pub const TRACE_SCHEMA: u32 = 1;

/// One line of a trace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum TraceLine {
    /// First line.
    Header {
        /// [`TRACE_SCHEMA`].
        schema: u32,
        /// fsfast version that wrote the trace.
        fsfast: String,
        /// Canonical protocol of the recorded filesystem.
        protocol: String,
        /// Endpoint (`scheme://host:port/namespace`), when known.
        endpoint: Option<String>,
        /// Wall-clock start, microseconds since the Unix epoch.
        started_unix_us: i64,
        /// Whether `Path` lines map path ids to names.
        keep_paths: bool,
    },
    /// One call or handle operation.
    Ev {
        /// Start, microseconds since the recording started.
        ts_us: u64,
        /// Task ordinal (first appearance); `u32::MAX` when the call ran
        /// outside a tokio task (e.g. under `block_on`).
        task: u32,
        /// Call id: groups the ranges of one `cat_ranges` call and the
        /// operations of one handle.
        call: u64,
        /// Operation.
        op: TraceOp,
        /// Path ordinal (first appearance).
        path: u32,
        /// Offset, for reads.
        off: Option<u64>,
        /// Length asked for (reads) or given (writes).
        len: Option<u64>,
        /// Bytes returned, entries listed, or similar.
        ret: Option<u64>,
        /// `ErrorKind` name of a failure.
        err: Option<String>,
        /// Duration in microseconds.
        dur_us: u64,
    },
    /// The size of a file, learned from `info`, a listing or an open.
    Size {
        /// Path ordinal.
        path: u32,
        /// Size in bytes.
        size: u64,
    },
    /// The real name behind a path ordinal (only with `keep_paths`).
    Path {
        /// Path ordinal.
        path: u32,
        /// The path.
        name: String,
    },
    /// Last line.
    End {
        /// Events recorded.
        events: u64,
    },
}

/// Operations a trace records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
#[allow(missing_docs)]
pub enum TraceOp {
    Info,
    Ls,
    Find,
    Exists,
    CatFile,
    CatRanges,
    PipeFile,
    PutFile,
    GetFile,
    CpFile,
    MvFile,
    RmFile,
    RmFiles,
    Mkdir,
    Makedirs,
    Rmdir,
    Touch,
    Sign,
    OpenRead,
    ReadAt,
    ReadRanges,
    CloseRead,
    OpenWrite,
    Write,
    Flush,
    CloseWrite,
    Abort,
}

#[derive(Default)]
struct Ids {
    paths: BTreeMap<String, u32>,
    tasks: BTreeMap<tokio::task::Id, u32>,
    sizes: BTreeMap<u32, u64>,
}

/// Writes trace lines to a sink. Shared by a [`RecordingFileSystem`] and
/// every handle it opens.
pub struct Recorder {
    sink: Mutex<Box<dyn Write + Send>>,
    start: tokio::time::Instant,
    ids: Mutex<Ids>,
    calls: AtomicU64,
    events: AtomicU64,
    keep_paths: bool,
    ended: std::sync::atomic::AtomicBool,
}

impl fmt::Debug for Recorder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Recorder")
            .field("events", &self.events.load(Ordering::Relaxed))
            .field("keep_paths", &self.keep_paths)
            .finish_non_exhaustive()
    }
}

impl Recorder {
    /// A recorder writing to `sink`; writes the header line now.
    pub fn new(
        sink: Box<dyn Write + Send>,
        protocol: &str,
        endpoint: Option<String>,
        keep_paths: bool,
    ) -> std::io::Result<Arc<Self>> {
        let started_unix_us =
            match fsfast_core::clock::wall_now().duration_since(std::time::UNIX_EPOCH) {
                Ok(d) => i64::try_from(d.as_micros()).unwrap_or(i64::MAX),
                Err(e) => -i64::try_from(e.duration().as_micros()).unwrap_or(i64::MAX),
            };
        let r = Arc::new(Recorder {
            sink: Mutex::new(sink),
            start: fsfast_core::clock::monotonic_now(),
            ids: Mutex::new(Ids::default()),
            calls: AtomicU64::new(0),
            events: AtomicU64::new(0),
            keep_paths,
            ended: std::sync::atomic::AtomicBool::new(false),
        });
        r.write(&TraceLine::Header {
            schema: TRACE_SCHEMA,
            fsfast: env!("CARGO_PKG_VERSION").to_owned(),
            protocol: protocol.to_owned(),
            endpoint,
            started_unix_us,
            keep_paths,
        })?;
        Ok(r)
    }

    fn write(&self, line: &TraceLine) -> std::io::Result<()> {
        let mut s = serde_json::to_vec(line).map_err(std::io::Error::other)?;
        s.push(b'\n');
        self.sink.lock().write_all(&s)
    }

    /// Write an event, size or path line; dropped once [`Recorder::finish`]
    /// wrote the end line (a trace ends with `End`; operations of handles
    /// still open after the recording stopped are not part of it).
    fn write_logged(&self, line: &TraceLine) {
        if self.ended.load(Ordering::Acquire) {
            return;
        }
        if let Err(e) = self.write(line) {
            tracing::warn!(target: "fsfast::tune", error = %e, "trace write failed");
        }
    }

    /// A new call id.
    fn call(&self) -> u64 {
        self.calls.fetch_add(1, Ordering::Relaxed)
    }

    /// The ordinal of `path` (emits a `Path` line on first use with
    /// `keep_paths`).
    fn path_id(&self, path: &str) -> u32 {
        let (id, new) = {
            let mut ids = self.ids.lock();
            match ids.paths.get(path) {
                Some(id) => (*id, false),
                None => {
                    let id = ids.paths.len() as u32;
                    ids.paths.insert(path.to_owned(), id);
                    (id, true)
                }
            }
        };
        if new && self.keep_paths {
            self.write_logged(&TraceLine::Path {
                path: id,
                name: path.to_owned(),
            });
        }
        id
    }

    fn task_id(&self) -> u32 {
        let Some(t) = tokio::task::try_id() else {
            return u32::MAX;
        };
        let mut ids = self.ids.lock();
        let next = ids.tasks.len() as u32;
        *ids.tasks.entry(t).or_insert(next)
    }

    /// Record the size of a path once (and again if it changes).
    fn size(&self, path: u32, size: u64) {
        let changed = self.ids.lock().sizes.insert(path, size) != Some(size);
        if changed {
            self.write_logged(&TraceLine::Size { path, size });
        }
    }

    fn since_start(&self, t: tokio::time::Instant) -> u64 {
        micros(t.saturating_duration_since(self.start))
    }

    #[allow(clippy::too_many_arguments)]
    fn ev(
        &self,
        started: tokio::time::Instant,
        call: u64,
        op: TraceOp,
        path: u32,
        off: Option<u64>,
        len: Option<u64>,
        ret: Option<u64>,
        err: Option<String>,
    ) {
        let now = fsfast_core::clock::monotonic_now();
        self.events.fetch_add(1, Ordering::Relaxed);
        self.write_logged(&TraceLine::Ev {
            ts_us: self.since_start(started),
            task: self.task_id(),
            call,
            op,
            path,
            off,
            len,
            ret,
            err,
            dur_us: micros(now.saturating_duration_since(started)),
        });
    }

    /// Write the end line and flush (once; later calls only flush).
    pub fn finish(&self) -> std::io::Result<()> {
        if !self.ended.swap(true, Ordering::AcqRel) {
            self.write(&TraceLine::End {
                events: self.events.load(Ordering::Relaxed),
            })?;
        }
        self.sink.lock().flush()
    }

    /// Events recorded so far.
    pub fn events(&self) -> u64 {
        self.events.load(Ordering::Relaxed)
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}

fn micros(d: Duration) -> u64 {
    u64::try_from(d.as_micros()).unwrap_or(u64::MAX)
}

fn err_name<T>(r: &Result<T>) -> Option<String> {
    r.as_ref().err().map(|e| format!("{:?}", e.kind()))
}

/// Run `fut`, then record one event for it.
macro_rules! rec {
    ($self:ident, $op:expr, $path:expr, $off:expr, $len:expr, $fut:expr, $ret:expr) => {{
        let started = fsfast_core::clock::monotonic_now();
        let path = $self.rec.path_id($path);
        let call = $self.rec.call();
        let res = $fut.await;
        let ret: Option<u64> = match &res {
            Ok(v) => ($ret)(v),
            Err(_) => None,
        };
        $self
            .rec
            .ev(started, call, $op, path, $off, $len, ret, err_name(&res));
        res
    }};
}

/// A transparent [`FileSystem`] decorator that records every call and
/// every handle operation of `inner` into a [`Recorder`]. Results, errors
/// and handles are passed through unchanged. `F` may be unsized
/// (`RecordingFileSystem<dyn FileSystem>` wraps a [`fsfast_core::DynFileSystem`]).
pub struct RecordingFileSystem<F: ?Sized> {
    inner: Arc<F>,
    rec: Arc<Recorder>,
}

impl<F: fmt::Debug + ?Sized> fmt::Debug for RecordingFileSystem<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RecordingFileSystem")
            .field("inner", &self.inner)
            .field("rec", &self.rec)
            .finish()
    }
}

impl<F> RecordingFileSystem<F> {
    /// Record `inner` into `rec`.
    pub fn new(inner: F, rec: Arc<Recorder>) -> Self {
        RecordingFileSystem {
            inner: Arc::new(inner),
            rec,
        }
    }
}

impl<F: ?Sized> RecordingFileSystem<F> {
    /// Record a shared filesystem (e.g. a `DynFileSystem`) into `rec`.
    pub fn from_arc(inner: Arc<F>, rec: Arc<Recorder>) -> Self {
        RecordingFileSystem { inner, rec }
    }

    /// The wrapped filesystem.
    pub fn inner(&self) -> &F {
        &self.inner
    }

    /// The recorder.
    pub fn recorder(&self) -> &Arc<Recorder> {
        &self.rec
    }
}

impl<F: FileSystem + ?Sized> RecordingFileSystem<F> {
    fn sizes(&self, infos: &[FileInfo]) {
        for i in infos {
            if i.is_file() {
                let p = self.rec.path_id(&i.name);
                self.rec.size(p, i.size);
            }
        }
    }
}

#[async_trait]
impl<F: FileSystem + ?Sized> FileSystem for RecordingFileSystem<F> {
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
        let r = rec!(
            self,
            TraceOp::Info,
            path,
            None,
            None,
            self.inner.info(path),
            |i: &FileInfo| Some(i.size)
        );
        if let Ok(i) = &r {
            self.sizes(std::slice::from_ref(i));
        }
        r
    }

    async fn ls(&self, path: &str) -> Result<Vec<FileInfo>> {
        let r = rec!(
            self,
            TraceOp::Ls,
            path,
            None,
            None,
            self.inner.ls(path),
            |v: &Vec<FileInfo>| Some(v.len() as u64)
        );
        if let Ok(v) = &r {
            self.sizes(v);
        }
        r
    }

    async fn find(&self, path: &str, opts: &FindOptions) -> Result<Vec<FileInfo>> {
        let r = rec!(
            self,
            TraceOp::Find,
            path,
            None,
            None,
            self.inner.find(path, opts),
            |v: &Vec<FileInfo>| Some(v.len() as u64)
        );
        if let Ok(v) = &r {
            self.sizes(v);
        }
        r
    }

    async fn exists(&self, path: &str) -> Result<bool> {
        rec!(
            self,
            TraceOp::Exists,
            path,
            None,
            None,
            self.inner.exists(path),
            |b: &bool| Some(u64::from(*b))
        )
    }

    async fn open_read(&self, path: &str, opts: &ReadOptions) -> Result<Arc<dyn ReadHandle>> {
        let started = fsfast_core::clock::monotonic_now();
        let pid = self.rec.path_id(path);
        let call = self.rec.call();
        let res = self.inner.open_read(path, opts).await;
        let ret = res.as_ref().ok().map(|h| h.size());
        self.rec.ev(
            started,
            call,
            TraceOp::OpenRead,
            pid,
            None,
            None,
            ret,
            err_name(&res),
        );
        let h = res?;
        self.rec.size(pid, h.size());
        Ok(Arc::new(RecordingReadHandle {
            inner: h,
            rec: self.rec.clone(),
            path: pid,
            call,
        }))
    }

    async fn open_write(&self, path: &str, opts: &WriteOptions) -> Result<Box<dyn WriteHandle>> {
        let started = fsfast_core::clock::monotonic_now();
        let pid = self.rec.path_id(path);
        let call = self.rec.call();
        let res = self.inner.open_write(path, opts).await;
        self.rec.ev(
            started,
            call,
            TraceOp::OpenWrite,
            pid,
            None,
            None,
            None,
            err_name(&res),
        );
        Ok(Box::new(RecordingWriteHandle {
            inner: res?,
            rec: self.rec.clone(),
            path: pid,
            call,
        }))
    }

    async fn cat_file(&self, path: &str, range: ByteRange) -> Result<Bytes> {
        let (off, len) = match range {
            ByteRange::Full => (None, None),
            ByteRange::From(s) => (Some(s), None),
            ByteRange::Bounded { start, end } => (Some(start), Some(end.saturating_sub(start))),
            ByteRange::Suffix(n) => (None, Some(n)),
        };
        rec!(
            self,
            TraceOp::CatFile,
            path,
            off,
            len,
            self.inner.cat_file(path, range),
            |b: &Bytes| Some(b.len() as u64)
        )
    }

    async fn cat_ranges(&self, path: &str, ranges: &[Range<u64>]) -> Result<Vec<Bytes>> {
        // One event per range, sharing a call id.
        let started = fsfast_core::clock::monotonic_now();
        let pid = self.rec.path_id(path);
        let call = self.rec.call();
        let res = self.inner.cat_ranges(path, ranges).await;
        let err = err_name(&res);
        for (i, r) in ranges.iter().enumerate() {
            let ret = res
                .as_ref()
                .ok()
                .and_then(|v| v.get(i))
                .map(|b| b.len() as u64);
            self.rec.ev(
                started,
                call,
                TraceOp::CatRanges,
                pid,
                Some(r.start),
                Some(r.end.saturating_sub(r.start)),
                ret,
                err.clone(),
            );
        }
        res
    }

    async fn pipe_file(&self, path: &str, data: Bytes, opts: &WriteOptions) -> Result<()> {
        let len = data.len() as u64;
        rec!(
            self,
            TraceOp::PipeFile,
            path,
            None,
            Some(len),
            self.inner.pipe_file(path, data, opts),
            |_: &()| None
        )
    }

    async fn rm_file(&self, path: &str) -> Result<()> {
        rec!(
            self,
            TraceOp::RmFile,
            path,
            None,
            None,
            self.inner.rm_file(path),
            |_: &()| None
        )
    }

    async fn rm_files(&self, paths: &[String]) -> Vec<Result<()>> {
        let started = fsfast_core::clock::monotonic_now();
        let call = self.rec.call();
        let ids: Vec<u32> = paths.iter().map(|p| self.rec.path_id(p)).collect();
        let res = self.inner.rm_files(paths).await;
        for (id, r) in ids.into_iter().zip(&res) {
            self.rec.ev(
                started,
                call,
                TraceOp::RmFiles,
                id,
                None,
                None,
                None,
                err_name(r),
            );
        }
        res
    }

    async fn mkdir(&self, path: &str, create_parents: bool) -> Result<()> {
        rec!(
            self,
            TraceOp::Mkdir,
            path,
            None,
            None,
            self.inner.mkdir(path, create_parents),
            |_: &()| None
        )
    }

    async fn makedirs(&self, path: &str, exist_ok: bool) -> Result<()> {
        rec!(
            self,
            TraceOp::Makedirs,
            path,
            None,
            None,
            self.inner.makedirs(path, exist_ok),
            |_: &()| None
        )
    }

    async fn rmdir(&self, path: &str) -> Result<()> {
        rec!(
            self,
            TraceOp::Rmdir,
            path,
            None,
            None,
            self.inner.rmdir(path),
            |_: &()| None
        )
    }

    async fn cp_file(&self, src: &str, dst: &str) -> Result<()> {
        let d = self.rec.path_id(dst);
        rec!(
            self,
            TraceOp::CpFile,
            src,
            None,
            None,
            self.inner.cp_file(src, dst),
            |_: &()| Some(u64::from(d))
        )
    }

    async fn mv_file(&self, src: &str, dst: &str) -> Result<()> {
        let d = self.rec.path_id(dst);
        rec!(
            self,
            TraceOp::MvFile,
            src,
            None,
            None,
            self.inner.mv_file(src, dst),
            |_: &()| Some(u64::from(d))
        )
    }

    async fn put_file(&self, local: &Path, remote: &str, opts: &WriteOptions) -> Result<()> {
        rec!(
            self,
            TraceOp::PutFile,
            remote,
            None,
            None,
            self.inner.put_file(local, remote, opts),
            |_: &()| None
        )
    }

    async fn get_file(&self, remote: &str, local: &Path) -> Result<()> {
        rec!(
            self,
            TraceOp::GetFile,
            remote,
            None,
            None,
            self.inner.get_file(remote, local),
            |_: &()| None
        )
    }

    async fn touch(&self, path: &str, truncate: bool) -> Result<()> {
        rec!(
            self,
            TraceOp::Touch,
            path,
            None,
            None,
            self.inner.touch(path, truncate),
            |_: &()| None
        )
    }

    async fn sign(&self, path: &str, expires: Duration) -> Result<String> {
        rec!(
            self,
            TraceOp::Sign,
            path,
            None,
            None,
            self.inner.sign(path, expires),
            |_: &String| None
        )
    }

    fn invalidate_cache(&self, path: Option<&str>) {
        self.inner.invalidate_cache(path)
    }

    async fn close(&self) -> Result<()> {
        let r = self.inner.close().await;
        if let Err(e) = self.rec.finish() {
            tracing::warn!(target: "fsfast::tune", error = %e, "trace flush failed");
        }
        r
    }
}

/// A read handle that records its operations.
#[derive(Debug)]
struct RecordingReadHandle {
    inner: Arc<dyn ReadHandle>,
    rec: Arc<Recorder>,
    path: u32,
    call: u64,
}

#[async_trait]
impl ReadHandle for RecordingReadHandle {
    fn info(&self) -> &FileInfo {
        self.inner.info()
    }

    fn size(&self) -> u64 {
        self.inner.size()
    }

    fn io_hints(&self) -> IoHints {
        self.inner.io_hints()
    }

    async fn read_at(&self, offset: u64, len: usize) -> Result<Bytes> {
        let started = fsfast_core::clock::monotonic_now();
        let res = self.inner.read_at(offset, len).await;
        let ret = res.as_ref().ok().map(|b| b.len() as u64);
        self.rec.ev(
            started,
            self.call,
            TraceOp::ReadAt,
            self.path,
            Some(offset),
            Some(len as u64),
            ret,
            err_name(&res),
        );
        res
    }

    async fn current_size(&self) -> Result<Option<u64>> {
        self.inner.current_size().await
    }

    async fn read_ranges(&self, ranges: &[Range<u64>]) -> Result<Vec<Bytes>> {
        let started = fsfast_core::clock::monotonic_now();
        let res = self.inner.read_ranges(ranges).await;
        let err = err_name(&res);
        for (i, r) in ranges.iter().enumerate() {
            let ret = res
                .as_ref()
                .ok()
                .and_then(|v| v.get(i))
                .map(|b| b.len() as u64);
            self.rec.ev(
                started,
                self.call,
                TraceOp::ReadRanges,
                self.path,
                Some(r.start),
                Some(r.end.saturating_sub(r.start)),
                ret,
                err.clone(),
            );
        }
        res
    }

    async fn close(&self) -> Result<()> {
        let started = fsfast_core::clock::monotonic_now();
        let res = self.inner.close().await;
        self.rec.ev(
            started,
            self.call,
            TraceOp::CloseRead,
            self.path,
            None,
            None,
            None,
            err_name(&res),
        );
        res
    }
}

/// A write handle that records its operations.
#[derive(Debug)]
struct RecordingWriteHandle {
    inner: Box<dyn WriteHandle>,
    rec: Arc<Recorder>,
    path: u32,
    call: u64,
}

impl RecordingWriteHandle {
    fn ev<T>(&self, started: tokio::time::Instant, op: TraceOp, len: Option<u64>, res: &Result<T>) {
        self.rec.ev(
            started,
            self.call,
            op,
            self.path,
            None,
            len,
            None,
            err_name(res),
        );
    }
}

#[async_trait]
impl WriteHandle for RecordingWriteHandle {
    async fn write(&mut self, data: Bytes) -> Result<()> {
        let started = fsfast_core::clock::monotonic_now();
        let len = data.len() as u64;
        let res = self.inner.write(data).await;
        self.ev(started, TraceOp::Write, Some(len), &res);
        res
    }

    async fn flush(&mut self) -> Result<()> {
        let started = fsfast_core::clock::monotonic_now();
        let res = self.inner.flush().await;
        self.ev(started, TraceOp::Flush, None, &res);
        res
    }

    async fn close(&mut self) -> Result<()> {
        let started = fsfast_core::clock::monotonic_now();
        let res = self.inner.close().await;
        let n = self.inner.bytes_written();
        self.ev(started, TraceOp::CloseWrite, Some(n), &res);
        if res.is_ok() {
            self.rec.size(self.path, n);
        }
        res
    }

    async fn abort(&mut self) -> Result<()> {
        let started = fsfast_core::clock::monotonic_now();
        let res = self.inner.abort().await;
        self.ev(started, TraceOp::Abort, None, &res);
        res
    }

    fn bytes_written(&self) -> u64 {
        self.inner.bytes_written()
    }
}

/// Parse a trace written by a [`Recorder`] (ignores blank lines).
pub fn parse(text: &str) -> std::result::Result<Vec<TraceLine>, serde_json::Error> {
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(serde_json::from_str)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A sink shared with the test.
    #[derive(Clone, Default)]
    struct Buf(Arc<Mutex<Vec<u8>>>);

    impl Write for Buf {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn schema_round_trip_and_unknown_fields() {
        let l = TraceLine::Ev {
            ts_us: 1,
            task: 0,
            call: 2,
            op: TraceOp::ReadAt,
            path: 3,
            off: Some(4),
            len: Some(5),
            ret: Some(5),
            err: None,
            dur_us: 6,
        };
        let s = serde_json::to_string(&l).unwrap();
        assert!(s.starts_with(r#"{"t":"ev""#), "{s}");
        assert!(s.contains(r#""op":"read_at""#), "{s}");
        assert_eq!(serde_json::from_str::<TraceLine>(&s).unwrap(), l);
        // Readers ignore unknown fields.
        let extra = s.replace(r#""dur_us":6"#, r#""dur_us":6,"future":1"#);
        assert_eq!(serde_json::from_str::<TraceLine>(&extra).unwrap(), l);
    }

    #[tokio::test(start_paused = true)]
    async fn recorder_ids_are_first_appearance_ordinals() {
        let buf = Buf::default();
        let rec = Recorder::new(Box::new(buf.clone()), "memory", None, true).unwrap();
        assert_eq!(rec.path_id("/b"), 0);
        assert_eq!(rec.path_id("/a"), 1);
        assert_eq!(rec.path_id("/b"), 0);
        rec.finish().unwrap();
        rec.finish().unwrap();
        let lines = parse(&String::from_utf8(buf.0.lock().clone()).unwrap()).unwrap();
        assert!(matches!(
            lines[0],
            TraceLine::Header {
                schema: 1,
                keep_paths: true,
                ..
            }
        ));
        assert_eq!(
            lines[1],
            TraceLine::Path {
                path: 0,
                name: "/b".into()
            }
        );
        assert_eq!(lines.last(), Some(&TraceLine::End { events: 0 }));
        assert_eq!(
            lines
                .iter()
                .filter(|l| matches!(l, TraceLine::End { .. }))
                .count(),
            1
        );
    }

    /// Lines after the end line are dropped: a handle still open when the
    /// recording stops (Python `fsfast.tuning.record`) cannot append
    /// events after `End`.
    #[tokio::test(start_paused = true)]
    async fn nothing_is_written_after_end() {
        let buf = Buf::default();
        let rec = Recorder::new(Box::new(buf.clone()), "memory", None, true).unwrap();
        let p = rec.path_id("/a");
        rec.ev(
            fsfast_core::clock::monotonic_now(),
            rec.call(),
            TraceOp::Info,
            p,
            None,
            None,
            None,
            None,
        );
        rec.finish().unwrap();
        let q = rec.path_id("/late");
        rec.size(q, 7);
        rec.ev(
            fsfast_core::clock::monotonic_now(),
            rec.call(),
            TraceOp::Info,
            q,
            None,
            None,
            None,
            None,
        );
        let lines = parse(&String::from_utf8(buf.0.lock().clone()).unwrap()).unwrap();
        assert_eq!(
            lines.last(),
            Some(&TraceLine::End { events: 1 }),
            "{lines:?}"
        );
        assert_eq!(lines.len(), 4, "header, path, event, end: {lines:?}");
    }
}
