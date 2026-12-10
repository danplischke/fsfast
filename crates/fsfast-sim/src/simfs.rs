//! `SimFs`: an engine-agnostic fault wrapper around any [`FileSystem`]
//! (docs/DST_PLAN.md section 8.1, the first slice).
//!
//! Each call may fail with an injected error *before* the wrapped backend
//! is called (error before effect) or, for calls that are one backend
//! operation, *after* it succeeded (error after effect: the operation is
//! applied and its response is lost). Decisions come from the world's
//! fault stream, and every injected fault is recorded in the history
//! against the client operation being polled, so the oracle knows the
//! ground truth.
//!
//! `put_file` and `get_file` are deliberately not forwarded: the trait's
//! default bodies (core's, over the `localio` seam) run, calling this
//! wrapper's `open_write`/`open_read`. That puts core's default
//! implementations under simulation, and keeps the wrapped backend's own
//! local-file code (which may bypass the seams; memory's does,
//! docs/DST_PLAN.md section 4.2) out of the world.

use std::ops::Range;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use fsfast_core::{
    ByteRange, Capabilities, Error, ErrorKind, FileInfo, FileSystem, FindOptions, IoHints,
    ReadHandle, ReadOptions, Result, WriteHandle, WriteOptions,
};

use crate::history::{History, Injected};
use crate::sched::current_op;
use crate::trace::Tag;
use crate::world::Sim;

/// Fault settings of a [`SimFs`] (drawn per seed by the world's swarm).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FaultConfig {
    /// Probability that a call fails before its effect.
    pub before: f64,
    /// Probability that a successful single-operation call reports an
    /// error after its effect.
    pub after: f64,
}

impl FaultConfig {
    /// No faults.
    pub const NONE: FaultConfig = FaultConfig {
        before: 0.0,
        after: 0.0,
    };
}

/// Error kinds a backend may report for a transient failure.
const KINDS: [ErrorKind; 4] = [
    ErrorKind::Io,
    ErrorKind::Timeout,
    ErrorKind::ConnectionFailed,
    ErrorKind::Throttled,
];

/// The fault wrapper.
#[derive(Debug)]
pub struct SimFs<F> {
    inner: F,
    sim: Sim,
    cfg: FaultConfig,
    history: Arc<Mutex<History>>,
}

impl<F: FileSystem> SimFs<F> {
    /// Wrap `inner`; injected faults are recorded in `history`.
    pub fn new(inner: F, sim: Sim, cfg: FaultConfig, history: Arc<Mutex<History>>) -> Self {
        SimFs {
            inner,
            sim,
            cfg,
            history,
        }
    }

    /// The wrapped backend.
    pub fn inner(&self) -> &F {
        &self.inner
    }

    fn draw_kind(&self) -> ErrorKind {
        *self.sim.streams().faults.pick(&KINDS)
    }

    fn record(&self, method: &str, inj: Injected) -> Error {
        let Some(op) = current_op() else {
            unreachable!("faults are only drawn inside an operation");
        };
        let (when, kind) = match inj {
            Injected::Before(k) => ("before", k),
            Injected::After(k) => ("after", k),
        };
        self.sim.trace().record_fmt(
            Tag::Fault,
            format_args!("op {} {method} {when} {kind:?}", op.id),
        );
        self.sim.stats_mut().faults += 1;
        self.history
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .inject(op.id, inj);
        Error::new(kind, format!("injected fault ({when} effect) in {method}"))
    }

    /// Fail before the effect?
    fn before(&self, method: &str) -> Result<()> {
        match current_op() {
            Some(op) if op.faults_ok && self.sim.streams().faults.chance(self.cfg.before) => {
                let k = self.draw_kind();
                Err(self.record(method, Injected::Before(k)))
            }
            _ => Ok(()),
        }
    }

    /// Replace a successful result with an error after the effect?
    fn after<T>(&self, method: &str, r: Result<T>) -> Result<T> {
        match (current_op(), &r) {
            (Some(op), Ok(_))
                if op.faults_ok
                    && op.after_effect_ok
                    && self.sim.streams().faults.chance(self.cfg.after) =>
            {
                let k = self.draw_kind();
                Err(self.record(method, Injected::After(k)))
            }
            _ => r,
        }
    }
}

#[fsfast_core::async_trait]
impl<F: FileSystem> FileSystem for SimFs<F> {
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
        self.before("info")?;
        let r = self.inner.info(path).await;
        self.after("info", r)
    }

    async fn ls(&self, path: &str) -> Result<Vec<FileInfo>> {
        self.before("ls")?;
        let r = self.inner.ls(path).await;
        self.after("ls", r)
    }

    async fn find(&self, path: &str, opts: &FindOptions) -> Result<Vec<FileInfo>> {
        self.before("find")?;
        let r = self.inner.find(path, opts).await;
        self.after("find", r)
    }

    async fn exists(&self, path: &str) -> Result<bool> {
        self.before("exists")?;
        let r = self.inner.exists(path).await;
        self.after("exists", r)
    }

    async fn open_read(&self, path: &str, opts: &ReadOptions) -> Result<Arc<dyn ReadHandle>> {
        self.before("open_read")?;
        let r = self.inner.open_read(path, opts).await;
        self.after("open_read", r)
    }

    async fn open_write(&self, path: &str, opts: &WriteOptions) -> Result<Box<dyn WriteHandle>> {
        self.before("open_write")?;
        let r = self.inner.open_write(path, opts).await;
        // On an after-effect fault the handle is dropped here, unreturned.
        self.after("open_write", r)
    }

    async fn cat_file(&self, path: &str, range: ByteRange) -> Result<Bytes> {
        self.before("cat_file")?;
        let r = self.inner.cat_file(path, range).await;
        self.after("cat_file", r)
    }

    async fn cat_ranges(&self, path: &str, ranges: &[Range<u64>]) -> Result<Vec<Bytes>> {
        self.before("cat_ranges")?;
        let r = self.inner.cat_ranges(path, ranges).await;
        self.after("cat_ranges", r)
    }

    async fn pipe_file(&self, path: &str, data: Bytes, opts: &WriteOptions) -> Result<()> {
        self.before("pipe_file")?;
        let r = self.inner.pipe_file(path, data, opts).await;
        self.after("pipe_file", r)
    }

    async fn rm_file(&self, path: &str) -> Result<()> {
        self.before("rm_file")?;
        let r = self.inner.rm_file(path).await;
        self.after("rm_file", r)
    }

    async fn rm_files(&self, paths: &[String]) -> Vec<Result<()>> {
        // Before-effect only: one error for every path.
        if let Err(e) = self.before("rm_files") {
            return paths
                .iter()
                .map(|_| Err(Error::new(e.kind(), e.message().to_owned())))
                .collect();
        }
        self.inner.rm_files(paths).await
    }

    async fn mkdir(&self, path: &str, create_parents: bool) -> Result<()> {
        self.before("mkdir")?;
        let r = self.inner.mkdir(path, create_parents).await;
        self.after("mkdir", r)
    }

    async fn makedirs(&self, path: &str, exist_ok: bool) -> Result<()> {
        self.before("makedirs")?;
        let r = self.inner.makedirs(path, exist_ok).await;
        self.after("makedirs", r)
    }

    async fn rmdir(&self, path: &str) -> Result<()> {
        self.before("rmdir")?;
        let r = self.inner.rmdir(path).await;
        self.after("rmdir", r)
    }

    async fn cp_file(&self, src: &str, dst: &str) -> Result<()> {
        self.before("cp_file")?;
        let r = self.inner.cp_file(src, dst).await;
        self.after("cp_file", r)
    }

    async fn mv_file(&self, src: &str, dst: &str) -> Result<()> {
        self.before("mv_file")?;
        let r = self.inner.mv_file(src, dst).await;
        self.after("mv_file", r)
    }

    async fn touch(&self, path: &str, truncate: bool) -> Result<()> {
        self.before("touch")?;
        let r = self.inner.touch(path, truncate).await;
        self.after("touch", r)
    }

    fn invalidate_cache(&self, path: Option<&str>) {
        self.inner.invalidate_cache(path);
    }

    async fn close(&self) -> Result<()> {
        self.inner.close().await
    }
}
