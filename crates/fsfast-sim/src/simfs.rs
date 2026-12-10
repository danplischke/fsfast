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
//! **Phase 1 mode** ([`SimFs::phase1`], docs/DST_PLAN.md section 8.1):
//! every call enters through a shared [`SimCtx`] (latency, bounded stalls,
//! a capacity model that throttles, before/after-effect errors, await-point
//! probes), handles are wrapped in [`SimReadHandle`]/[`SimWriteHandle`]
//! (peer contract violations, unpinned reads, close failures, a
//! write-handle state-machine checker, a registry of open handles),
//! `rm_files` may apply only part of a batch, capabilities can be masked,
//! I/O hints overridden, and [`VObj`] virtual large objects are served
//! under chosen paths. Every primitive that may change the substrate is
//! followed by an observation for the version log ([`crate::versions`]).
//! Without `phase1` the wrapper behaves exactly as in Phase 0.
//!
//! `put_file` and `get_file` are deliberately not forwarded: the trait's
//! default bodies (core's, over the `localio` seam) run, calling this
//! wrapper's `open_write`/`open_read`. That puts core's default
//! implementations under simulation, and keeps the wrapped backend's own
//! local-file code (which may bypass the seams; memory's does,
//! docs/DST_PLAN.md section 4.2) out of the world.

use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use fsfast_core::{
    ByteRange, Capabilities, Error, ErrorKind, FileInfo, FileSystem, FindOptions, IoHints,
    ReadHandle, ReadOptions, Result, WriteHandle, WriteOptions,
};

use crate::handles::SimCtx;
#[allow(unused_imports)] // referenced by the module docs
use crate::handles::{SimReadHandle, SimWriteHandle};
use crate::history::{History, Injected};
use crate::sched::current_op;
use crate::trace::Tag;
use crate::vobj::{VObj, VirtualHandle};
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
    p1: Option<Arc<SimCtx>>,
    vobjs: BTreeMap<String, VObj>,
}

/// Run a Phase 1 primitive: enter (faults, probe), call, observe when it
/// may mutate, maybe fail after the effect.
macro_rules! p1_call {
    ($self:ident, $label:literal, $mutates:expr, $call:expr) => {
        if let Some(c) = &$self.p1 {
            let g = c.enter($label).await?;
            let r = $call.await;
            g.done();
            if $mutates {
                c.observe();
            }
            return c.after($label, r);
        }
    };
}

impl<F: FileSystem> SimFs<F> {
    /// Wrap `inner`; injected faults are recorded in `history`.
    pub fn new(inner: F, sim: Sim, cfg: FaultConfig, history: Arc<Mutex<History>>) -> Self {
        SimFs {
            inner,
            sim,
            cfg,
            history,
            p1: None,
            vobjs: BTreeMap::new(),
        }
    }

    /// Wrap `inner` in Phase 1 mode with the shared context `ctx` (see the
    /// module docs).
    pub fn phase1(inner: F, ctx: Arc<SimCtx>) -> Self {
        SimFs {
            inner,
            sim: ctx.sim.clone(),
            cfg: FaultConfig::NONE,
            history: Arc::new(Mutex::new(History::new())),
            p1: Some(ctx),
            vobjs: BTreeMap::new(),
        }
    }

    /// Serve the virtual object `obj` under the canonical path `path`
    /// (`info` and `open_read`; Phase 1 mode).
    pub fn with_vobj(mut self, path: &str, obj: VObj) -> Self {
        self.vobjs.insert(path.to_owned(), obj);
        self
    }

    /// The Phase 1 context, if any.
    pub fn ctx(&self) -> Option<&Arc<SimCtx>> {
        self.p1.as_ref()
    }

    fn vobj(&self, path: &str) -> Option<(String, VObj)> {
        if self.vobjs.is_empty() {
            return None;
        }
        let p = fsfast_core::path::normalize(path);
        let p = if p.starts_with('/') {
            p
        } else {
            format!("/{p}")
        };
        self.vobjs.get(&p).map(|o| (p, *o))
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
        let mut c = self.inner.capabilities();
        if let Some(ctx) = &self.p1 {
            let m = ctx.cfg.mask;
            c.append &= !m.append;
            c.atomic_rename &= !m.atomic_rename;
            c.conditional_create &= !m.conditional_create;
        }
        c
    }

    fn io_hints(&self) -> IoHints {
        match self.p1.as_ref().and_then(|c| c.cfg.hints) {
            Some(h) => h,
            None => self.inner.io_hints(),
        }
    }

    async fn info(&self, path: &str) -> Result<FileInfo> {
        if let (Some(c), Some((name, o))) = (&self.p1, self.vobj(path)) {
            c.enter("info").await?.done();
            return Ok(FileInfo::file(&name, o.size));
        }
        p1_call!(self, "info", false, self.inner.info(path));
        self.before("info")?;
        let r = self.inner.info(path).await;
        self.after("info", r)
    }

    async fn ls(&self, path: &str) -> Result<Vec<FileInfo>> {
        p1_call!(self, "ls", false, self.inner.ls(path));
        self.before("ls")?;
        let r = self.inner.ls(path).await;
        self.after("ls", r)
    }

    async fn find(&self, path: &str, opts: &FindOptions) -> Result<Vec<FileInfo>> {
        p1_call!(self, "find", false, self.inner.find(path, opts));
        self.before("find")?;
        let r = self.inner.find(path, opts).await;
        self.after("find", r)
    }

    async fn exists(&self, path: &str) -> Result<bool> {
        p1_call!(self, "exists", false, self.inner.exists(path));
        self.before("exists")?;
        let r = self.inner.exists(path).await;
        self.after("exists", r)
    }

    async fn open_read(&self, path: &str, opts: &ReadOptions) -> Result<Arc<dyn ReadHandle>> {
        if let Some(c) = &self.p1 {
            let g = c.enter("open_read").await?;
            let r = match self.vobj(path) {
                Some((name, o)) => {
                    let h = VirtualHandle::new(&name, o, self.io_hints());
                    Ok(Arc::new(h) as Arc<dyn ReadHandle>)
                }
                None => self.inner.open_read(path, opts).await,
            };
            g.done();
            let r = c.after("open_read", r)?;
            return Ok(Arc::new(c.wrap_read(r, path)));
        }
        self.before("open_read")?;
        let r = self.inner.open_read(path, opts).await;
        self.after("open_read", r)
    }

    async fn open_write(&self, path: &str, opts: &WriteOptions) -> Result<Box<dyn WriteHandle>> {
        if let Some(c) = &self.p1 {
            let g = c.enter("open_write").await?;
            let t = c.now();
            let r = self.inner.open_write(path, opts).await;
            g.done();
            // Wrapped before the after-effect fault, so a handle dropped
            // unreturned is still tracked (and observed when it publishes).
            let r =
                r.map(|w| Box::new(c.wrap_write(w, path, opts.mode, t)) as Box<dyn WriteHandle>);
            c.observe();
            return c.after("open_write", r);
        }
        self.before("open_write")?;
        let r = self.inner.open_write(path, opts).await;
        // On an after-effect fault the handle is dropped here, unreturned.
        self.after("open_write", r)
    }

    async fn cat_file(&self, path: &str, range: ByteRange) -> Result<Bytes> {
        p1_call!(self, "cat_file", false, self.inner.cat_file(path, range));
        self.before("cat_file")?;
        let r = self.inner.cat_file(path, range).await;
        self.after("cat_file", r)
    }

    async fn cat_ranges(&self, path: &str, ranges: &[Range<u64>]) -> Result<Vec<Bytes>> {
        p1_call!(
            self,
            "cat_ranges",
            false,
            self.inner.cat_ranges(path, ranges)
        );
        self.before("cat_ranges")?;
        let r = self.inner.cat_ranges(path, ranges).await;
        self.after("cat_ranges", r)
    }

    async fn pipe_file(&self, path: &str, data: Bytes, opts: &WriteOptions) -> Result<()> {
        p1_call!(
            self,
            "pipe_file",
            true,
            self.inner.pipe_file(path, data, opts)
        );
        self.before("pipe_file")?;
        let r = self.inner.pipe_file(path, data, opts).await;
        self.after("pipe_file", r)
    }

    async fn rm_file(&self, path: &str) -> Result<()> {
        p1_call!(self, "rm_file", true, self.inner.rm_file(path));
        self.before("rm_file")?;
        let r = self.inner.rm_file(path).await;
        self.after("rm_file", r)
    }

    async fn rm_files(&self, paths: &[String]) -> Vec<Result<()>> {
        if let Some(c) = &self.p1 {
            let g = match c.enter("rm_files").await {
                Ok(g) => g,
                Err(e) => {
                    return paths
                        .iter()
                        .map(|_| Err(Error::new(e.kind(), e.message().to_owned())))
                        .collect();
                }
            };
            // Partial effect: only a prefix of the batch is applied; the
            // rest reports an error.
            let cut = if paths.len() > 1 && c.partial() {
                c.sim.streams().faults.below(paths.len() as u64) as usize
            } else {
                paths.len()
            };
            let mut out = self.inner.rm_files(&paths[..cut]).await;
            g.done();
            c.observe();
            if cut < paths.len() {
                let e = c.partial_error("rm_files");
                out.extend(
                    paths[cut..]
                        .iter()
                        .map(|_| Err(Error::new(e.kind(), e.message().to_owned()))),
                );
            }
            return out;
        }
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
        if let Some(c) = &self.p1 {
            // Oracle attribution: the default `makedirs` reached `mkdir`
            // (its race window), see the core world's `makedirs-race`.
            c.flag("mkdir-called");
        }
        p1_call!(self, "mkdir", true, self.inner.mkdir(path, create_parents));
        self.before("mkdir")?;
        let r = self.inner.mkdir(path, create_parents).await;
        self.after("mkdir", r)
    }

    async fn makedirs(&self, path: &str, exist_ok: bool) -> Result<()> {
        p1_call!(self, "makedirs", true, self.inner.makedirs(path, exist_ok));
        self.before("makedirs")?;
        let r = self.inner.makedirs(path, exist_ok).await;
        self.after("makedirs", r)
    }

    async fn rmdir(&self, path: &str) -> Result<()> {
        p1_call!(self, "rmdir", true, self.inner.rmdir(path));
        self.before("rmdir")?;
        let r = self.inner.rmdir(path).await;
        self.after("rmdir", r)
    }

    async fn cp_file(&self, src: &str, dst: &str) -> Result<()> {
        p1_call!(self, "cp_file", true, self.inner.cp_file(src, dst));
        self.before("cp_file")?;
        let r = self.inner.cp_file(src, dst).await;
        self.after("cp_file", r)
    }

    async fn mv_file(&self, src: &str, dst: &str) -> Result<()> {
        p1_call!(self, "mv_file", true, self.inner.mv_file(src, dst));
        self.before("mv_file")?;
        let r = self.inner.mv_file(src, dst).await;
        self.after("mv_file", r)
    }

    async fn touch(&self, path: &str, truncate: bool) -> Result<()> {
        p1_call!(self, "touch", true, self.inner.touch(path, truncate));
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
