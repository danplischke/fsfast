//! The Phase 1 fault context and the three handle wrappers of
//! docs/DST_PLAN.md section 8.1: [`SimReadHandle`], [`SimWriteHandle`] and
//! [`SimPartSink`], plus the [`Registry`] of open handles that the
//! no-leak oracle (section 4.5, family 4) reads at quiescence.
//!
//! [`SimCtx`] is shared by [`crate::simfs::SimFs`] (Phase 1 mode) and the
//! wrappers. Each simulated primitive enters through [`SimCtx::enter`],
//! which opens an await-point probe ([`crate::cover`]) and applies, in
//! order and per the seed's swarm configuration: latency (timing), a long
//! stall (hang, bounded so the world stays live), throttling from a
//! capacity model (in-flight primitives above `capacity`), and an injected
//! error before the effect. [`SimCtx::after`] may then replace a
//! successful result with an error after the effect (the response is
//! lost). Every injected fault is counted under its class
//! (`fault:<class>` [`crate::cover::sometimes`] counters), traced, and
//! recorded in the history when the world keeps one.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use bytes::Bytes;
use fsfast_core::{
    Error, ErrorKind, FileInfo, IoHints, ReadHandle, Result, WriteHandle, WriteMode,
};
use fsfast_engine::PartSink;

use crate::cover::{Cover, Probe, sometimes};
use crate::history::{History, Injected};
use crate::sched::current_op;
use crate::trace::Tag;
use crate::versions::Versions;
use crate::world::Sim;

/// Capability flags a [`crate::simfs::SimFs`] reports as absent, to drive
/// the code paths callers take without them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CapsMask {
    /// Report `append: false`.
    pub append: bool,
    /// Report `atomic_rename: false`.
    pub atomic_rename: bool,
    /// Report `conditional_create: false`.
    pub conditional_create: bool,
}

/// Phase 1 fault settings, drawn per seed (swarm).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SimConfig {
    /// Probability of an error before the effect, per primitive.
    pub before: f64,
    /// Probability of an error after the effect, per single-effect
    /// primitive.
    pub after: f64,
    /// Probability of added latency, and its maximum.
    pub latency: (f64, Duration),
    /// Probability of a long stall, and its length (hang class, bounded).
    pub stall: (f64, Duration),
    /// Capacity model: primitives in flight above this many may be
    /// throttled, with the given probability.
    pub capacity: Option<(usize, f64)>,
    /// Probability that a batch delete applies only part of the batch.
    pub partial_batch: f64,
    /// Probability that `read_at` returns fewer bytes than the contract
    /// requires while not at end of file (peer contract violation).
    pub short_read: f64,
    /// Read handles read the *current* content (not pinned to the version
    /// at open) and report `current_size`, like a local file.
    pub unpinned: bool,
    /// Capabilities reported as absent.
    pub mask: CapsMask,
    /// I/O hints reported by the filesystem and its handles.
    pub hints: Option<IoHints>,
    /// Inject faults also into primitives polled outside a client
    /// operation (background tasks such as readahead fetches).
    pub background_faults: bool,
}

impl SimConfig {
    /// No faults, no latency, nothing masked.
    pub const QUIET: SimConfig = SimConfig {
        before: 0.0,
        after: 0.0,
        latency: (0.0, Duration::ZERO),
        stall: (0.0, Duration::ZERO),
        capacity: None,
        partial_batch: 0.0,
        short_read: 0.0,
        unpinned: false,
        mask: CapsMask {
            append: false,
            atomic_rename: false,
            conditional_create: false,
        },
        hints: None,
        background_faults: false,
    };
}

/// Error kinds of transient failures, and one non-retryable kind (policy
/// oracle: non-retryable errors are tried once).
const KINDS: [ErrorKind; 5] = [
    ErrorKind::Io,
    ErrorKind::Timeout,
    ErrorKind::ConnectionFailed,
    ErrorKind::Throttled,
    ErrorKind::PermissionDenied,
];

/// What one write handle's inner close made durable.
#[derive(Debug, Clone)]
pub struct CloseRec {
    /// The client operation that closed it (`None`: outside operations).
    pub op: Option<u64>,
    /// The operation that opened the handle.
    pub open_op: Option<u64>,
    /// The handle's path as given to `open_write`.
    pub path: String,
    /// Open mode.
    pub mode: WriteMode,
    /// Bytes the inner handle accepted, in order.
    pub data: Vec<u8>,
    /// Version-log instant taken just before the handle was opened.
    pub opened_at: u64,
    /// The handle was dropped while open and the drop changed the target
    /// (the inner handle publishes on drop, as `fsfast-memory` does).
    pub on_drop: bool,
}

/// Handle kinds in the [`Registry`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandleKind {
    /// A read handle.
    Read,
    /// A write handle.
    Write,
}

/// One registered handle.
#[derive(Debug, Clone)]
pub struct HandleRec {
    /// Read or write.
    pub kind: HandleKind,
    /// Path as opened.
    pub path: String,
    /// The operation that opened it.
    pub open_op: Option<u64>,
    /// The inner handle's close (or, for writes, close or abort) ran
    /// successfully.
    pub finished: bool,
    /// The wrapper was dropped.
    pub dropped: bool,
    /// Calls to `close` on the wrapper.
    pub close_calls: u32,
}

/// Open handles of one world.
#[derive(Debug, Default)]
pub struct Registry {
    inner: Mutex<BTreeMap<u64, HandleRec>>,
}

impl Registry {
    fn lock(&self) -> MutexGuard<'_, BTreeMap<u64, HandleRec>> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn add(&self, id: u64, rec: HandleRec) {
        self.lock().insert(id, rec);
    }

    fn update(&self, id: u64, f: impl FnOnce(&mut HandleRec)) {
        if let Some(r) = self.lock().get_mut(&id) {
            f(r);
        }
    }

    /// Handle `id`'s record.
    pub fn get(&self, id: u64) -> Option<HandleRec> {
        self.lock().get(&id).cloned()
    }

    /// Handles neither finished nor dropped (leaks at quiescence).
    pub fn live(&self) -> Vec<(u64, HandleRec)> {
        self.lock()
            .iter()
            .filter(|(_, r)| !r.dropped && !r.finished)
            .map(|(i, r)| (*i, r.clone()))
            .collect()
    }

    /// Every record.
    pub fn all(&self) -> Vec<(u64, HandleRec)> {
        self.lock().iter().map(|(i, r)| (*i, r.clone())).collect()
    }
}

/// Request and byte counters per primitive (cost oracle, family 8).
#[derive(Debug, Default, Clone)]
pub struct Cost {
    /// Calls that reached the substrate, per primitive label.
    pub calls: BTreeMap<&'static str, u64>,
    /// Bytes returned by `read_at`.
    pub bytes_read: u64,
    /// Bytes requested by `read_at`.
    pub bytes_requested: u64,
    /// Bytes requested by `read_at` calls in flight right now.
    pub read_inflight: u64,
    /// Peak of `read_inflight`.
    pub read_inflight_peak: u64,
    /// Peak number of primitives in flight.
    pub inflight_peak: usize,
    /// Per client operation: `(read_at calls, bytes returned by read_at,
    /// peak bytes requested by its read_at calls in flight)`.
    pub per_op: BTreeMap<u64, (u64, u64, u64)>,
    /// Per client operation: every `read_at` that returned data, as
    /// `(offset, bytes returned)` in completion order. The cost oracle of a
    /// chunked copy needs the offsets to tell the chunks it wrote from the
    /// in-flight chunks it legitimately dropped (F-p1-003, G-3).
    pub per_op_reads: BTreeMap<u64, Vec<(u64, u64)>>,
}

/// State shared by a Phase 1 [`crate::simfs::SimFs`] and its handles.
pub struct SimCtx {
    /// The world.
    pub sim: Sim,
    /// Fault settings.
    pub cfg: SimConfig,
    /// Await-point probes.
    pub cover: Arc<Cover>,
    /// Ground truth of the substrate, when the world observes it.
    pub versions: Option<Arc<Versions>>,
    /// Open handles.
    pub registry: Registry,
    history: Option<Arc<Mutex<History>>>,
    inflight: AtomicUsize,
    next_handle: AtomicU64,
    closes: Mutex<Vec<CloseRec>>,
    cost: Mutex<Cost>,
    /// State-machine violations seen on inner write handles.
    violations: Mutex<Vec<String>>,
    /// Per client operation: notable things that happened inside it
    /// (`short-read`, `unpinned-short`, ...), for oracle attribution.
    flags: Mutex<BTreeMap<u64, std::collections::BTreeSet<&'static str>>>,
    /// All faults off (a world's heal phase), whatever `cfg` says.
    quiet: std::sync::atomic::AtomicBool,
    /// Short reads injected so far, in or outside operations.
    short_reads: AtomicU64,
}

impl std::fmt::Debug for SimCtx {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SimCtx")
            .field("cfg", &self.cfg)
            .finish_non_exhaustive()
    }
}

/// An entered primitive: the probe and the in-flight count, released on
/// drop.
pub struct Entered<'a> {
    ctx: &'a SimCtx,
    probe: Option<Probe>,
}

impl Entered<'_> {
    /// The primitive completed (probe closed).
    pub fn done(mut self) {
        if let Some(p) = self.probe.take() {
            p.done();
        }
    }
}

impl Drop for Entered<'_> {
    fn drop(&mut self) {
        self.ctx.inflight.fetch_sub(1, Ordering::Relaxed);
    }
}

impl SimCtx {
    /// A context for `sim` with `cfg`.
    pub fn new(
        sim: Sim,
        cfg: SimConfig,
        cover: Arc<Cover>,
        versions: Option<Arc<Versions>>,
        history: Option<Arc<Mutex<History>>>,
    ) -> Arc<Self> {
        Arc::new(SimCtx {
            sim,
            cfg,
            cover,
            versions,
            registry: Registry::default(),
            history,
            inflight: AtomicUsize::new(0),
            next_handle: AtomicU64::new(1),
            closes: Mutex::new(Vec::new()),
            cost: Mutex::new(Cost::default()),
            violations: Mutex::new(Vec::new()),
            flags: Mutex::new(BTreeMap::new()),
            quiet: std::sync::atomic::AtomicBool::new(false),
            short_reads: AtomicU64::new(0),
        })
    }

    /// Turn every injected fault off (`true`) or back on: the heal phase
    /// of a world, after which operations must succeed.
    pub fn set_quiet(&self, quiet: bool) {
        self.quiet.store(quiet, Ordering::Relaxed);
    }

    /// Short reads injected so far (attribution of background reads,
    /// which carry no operation flag).
    pub fn short_reads(&self) -> u64 {
        self.short_reads.load(Ordering::Relaxed)
    }

    fn faults_here(&self) -> bool {
        if self.quiet.load(Ordering::Relaxed) {
            return false;
        }
        match current_op() {
            Some(op) => op.faults_ok,
            None => self.cfg.background_faults,
        }
    }

    fn after_ok_here(&self) -> bool {
        if self.quiet.load(Ordering::Relaxed) {
            return false;
        }
        match current_op() {
            Some(op) => op.faults_ok && op.after_effect_ok,
            None => self.cfg.background_faults,
        }
    }

    /// Flag `what` on the operation being polled.
    pub fn flag(&self, what: &'static str) {
        if let Some(op) = current_op() {
            self.flags
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .entry(op.id)
                .or_default()
                .insert(what);
        }
    }

    /// Flags raised inside operation `op`.
    pub fn flags_of(&self, op: u64) -> std::collections::BTreeSet<&'static str> {
        self.flags
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&op)
            .cloned()
            .unwrap_or_default()
    }

    /// Count a substrate call.
    pub fn count(&self, label: &'static str) {
        *self.cost().calls.entry(label).or_default() += 1;
    }

    /// The cost counters.
    pub fn cost(&self) -> MutexGuard<'_, Cost> {
        self.cost.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Bytes the inner handles' closes made durable, in order.
    pub fn closes(&self) -> Vec<CloseRec> {
        self.closes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Write-handle state-machine violations.
    pub fn violations(&self) -> Vec<String> {
        self.violations
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn violation(&self, msg: String) {
        self.sim
            .trace()
            .record_str(Tag::Note, &format!("violation {msg}"));
        self.violations
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(msg);
    }

    /// Observe the substrate (after a primitive that may have changed it).
    pub fn observe(&self) {
        if let Some(v) = &self.versions {
            v.observe();
        }
    }

    /// The version log's current instant (0 without a log).
    pub fn now(&self) -> u64 {
        self.versions.as_ref().map(|v| v.now()).unwrap_or(0)
    }

    /// A fresh handle id.
    pub fn handle_id(&self) -> u64 {
        self.next_handle.fetch_add(1, Ordering::Relaxed)
    }

    fn record(&self, label: &str, inj: Injected, class: &str) -> Error {
        let (when, kind) = match inj {
            Injected::Before(k) => ("before", k),
            Injected::After(k) => ("after", k),
        };
        let op = current_op().map(|o| o.id);
        self.sim.trace().record_fmt(
            Tag::Fault,
            format_args!("op {op:?} {label} {when} {kind:?} ({class})"),
        );
        self.sim.stats_mut().faults += 1;
        sometimes(&self.sim, class);
        if let (Some(h), Some(id)) = (&self.history, op) {
            h.lock().unwrap_or_else(|e| e.into_inner()).inject(id, inj);
        }
        Error::new(kind, format!("injected fault ({when} effect) in {label}"))
    }

    fn draw_kind(&self) -> ErrorKind {
        let f = &self.sim.streams().faults;
        if f.chance(0.1) {
            ErrorKind::PermissionDenied
        } else {
            *f.pick(&KINDS[..4])
        }
    }

    /// Enter primitive `label`: probe, timing, hang, capacity and
    /// before-effect faults.
    pub async fn enter(&self, label: &'static str) -> Result<Entered<'_>> {
        let probe = self.cover.probe(label);
        let n = self.inflight.fetch_add(1, Ordering::Relaxed) + 1;
        {
            let mut c = self.cost();
            c.inflight_peak = c.inflight_peak.max(n);
        }
        let entered = Entered {
            ctx: self,
            probe: Some(probe),
        };
        let faults = self.faults_here();
        let lat = &self.sim.streams().latency;
        if self.cfg.latency.0 > 0.0 && lat.chance(self.cfg.latency.0) {
            let max = self.cfg.latency.1.as_nanos().max(1) as u64;
            let d = Duration::from_nanos(lat.range(1, max));
            sometimes(&self.sim, "fault:timing");
            tokio::time::sleep(d).await;
        }
        // A granted stall extends the liveness bound by its length; the
        // stall budget keeps that extension bounded (`Sim::grant_stall`).
        if faults
            && self.cfg.stall.0 > 0.0
            && lat.chance(self.cfg.stall.0)
            && self.sim.grant_stall(self.cfg.stall.1)
        {
            sometimes(&self.sim, "fault:hang");
            self.sim
                .trace()
                .record_fmt(Tag::Fault, format_args!("{label} stall"));
            tokio::time::sleep(self.cfg.stall.1).await;
        }
        let fs = &self.sim.streams().faults;
        if faults
            && let Some((cap, p)) = self.cfg.capacity
            && self.inflight.load(Ordering::Relaxed) > cap
            && fs.chance(p)
        {
            return Err(self.record(
                label,
                Injected::Before(ErrorKind::Throttled),
                "fault:capacity",
            ));
        }
        if faults && fs.chance(self.cfg.before) {
            let k = self.draw_kind();
            return Err(self.record(label, Injected::Before(k), "fault:error-before-effect"));
        }
        self.count(label);
        Ok(entered)
    }

    /// Maybe replace a successful single-effect result with an error after
    /// the effect.
    pub fn after<T>(&self, label: &str, r: Result<T>) -> Result<T> {
        if r.is_ok() && self.after_ok_here() && self.sim.streams().faults.chance(self.cfg.after) {
            let k = self.draw_kind();
            return Err(self.record(label, Injected::After(k), "fault:error-after-effect"));
        }
        r
    }

    /// Whether a batch should be applied only partly (partial effect).
    pub fn partial(&self) -> bool {
        self.faults_here() && self.sim.streams().faults.chance(self.cfg.partial_batch)
    }

    /// Record a partial-effect fault.
    pub fn partial_error(&self, label: &str) -> Error {
        let k = self.draw_kind();
        self.record(label, Injected::After(k), "fault:partial-effect")
    }

    /// Wrap a read handle opened at `path`.
    pub fn wrap_read(self: &Arc<Self>, inner: Arc<dyn ReadHandle>, path: &str) -> SimReadHandle {
        let id = self.handle_id();
        self.registry.add(
            id,
            HandleRec {
                kind: HandleKind::Read,
                path: path.to_owned(),
                open_op: current_op().map(|o| o.id),
                finished: false,
                dropped: false,
                close_calls: 0,
            },
        );
        let canonical = inner.info().name.clone();
        SimReadHandle {
            inner,
            ctx: self.clone(),
            id,
            canonical,
        }
    }

    /// Wrap a write handle opened at `path` with `mode`.
    pub fn wrap_write(
        self: &Arc<Self>,
        inner: Box<dyn WriteHandle>,
        path: &str,
        mode: WriteMode,
        opened_at: u64,
    ) -> SimWriteHandle {
        let id = self.handle_id();
        let open_op = current_op().map(|o| o.id);
        self.registry.add(
            id,
            HandleRec {
                kind: HandleKind::Write,
                path: path.to_owned(),
                open_op,
                finished: false,
                dropped: false,
                close_calls: 0,
            },
        );
        SimWriteHandle {
            inner: Some(inner),
            ctx: self.clone(),
            id,
            path: path.to_owned(),
            mode,
            open_op,
            state: WState::Open,
            poisoned: false,
            accepted: Vec::new(),
            opened_at,
        }
    }
}

/// A read handle with faults, peer contract violations, an optional
/// unpinned mode and leak tracking.
pub struct SimReadHandle {
    inner: Arc<dyn ReadHandle>,
    ctx: Arc<SimCtx>,
    id: u64,
    canonical: String,
}

impl std::fmt::Debug for SimReadHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SimReadHandle")
            .field("id", &self.id)
            .field("path", &self.canonical)
            .finish()
    }
}

impl SimReadHandle {
    /// The registry id.
    pub fn id(&self) -> u64 {
        self.id
    }

    fn current(&self) -> Result<Bytes> {
        let v = self
            .ctx
            .versions
            .as_ref()
            .ok_or_else(|| Error::new(ErrorKind::Other, "unpinned reads need a version log"))?;
        v.current(&self.canonical)
            .ok_or_else(|| Error::not_found(&self.canonical))
    }
}

struct InflightBytes<'a> {
    ctx: &'a SimCtx,
    n: u64,
}

impl Drop for InflightBytes<'_> {
    fn drop(&mut self) {
        self.ctx.cost().read_inflight -= self.n;
    }
}

#[fsfast_core::async_trait]
impl ReadHandle for SimReadHandle {
    fn info(&self) -> &FileInfo {
        self.inner.info()
    }

    fn io_hints(&self) -> IoHints {
        self.ctx.cfg.hints.unwrap_or_else(|| self.inner.io_hints())
    }

    async fn read_at(&self, offset: u64, len: usize) -> Result<Bytes> {
        let op = current_op().map(|o| o.id);
        let _bytes = {
            let mut c = self.ctx.cost();
            c.read_inflight += len as u64;
            c.read_inflight_peak = c.read_inflight_peak.max(c.read_inflight);
            c.bytes_requested += len as u64;
            let now = c.read_inflight;
            if let Some(op) = op {
                let e = c.per_op.entry(op).or_default();
                e.0 += 1;
                e.2 = e.2.max(now);
            }
            InflightBytes {
                ctx: &self.ctx,
                n: len as u64,
            }
        };
        let g = self.ctx.enter("read_at").await?;
        let (r, size) = if self.ctx.cfg.unpinned {
            match self.current() {
                Ok(cur) => {
                    let n = cur.len() as u64;
                    let s = offset.min(n) as usize;
                    let e = offset.saturating_add(len as u64).min(n) as usize;
                    let at_open = self.inner.size();
                    let want = offset.saturating_add(len as u64).min(at_open);
                    if (e as u64) < want {
                        // The file shrank since open: a legitimate short
                        // read for an unpinned handle (`current_size`).
                        // Also the Phase 1 form of the "stream" fault
                        // class (DST_PLAN section 7: EOF at byte N in the
                        // middle of a read); byte-level stream faults come
                        // with SimNet in later phases.
                        self.ctx.flag("unpinned-short");
                        sometimes(&self.ctx.sim, "unpinned-short-read");
                        sometimes(&self.ctx.sim, "fault:stream");
                    }
                    (Ok(cur.slice(s..e)), n)
                }
                Err(e) => (Err(e), 0),
            }
        } else {
            (self.inner.read_at(offset, len).await, self.inner.size())
        };
        g.done();
        let r = match r {
            Ok(b)
                if b.len() > 1
                    && offset + (len as u64) < size
                    && self.ctx.faults_here()
                    && self
                        .ctx
                        .sim
                        .streams()
                        .faults
                        .chance(self.ctx.cfg.short_read) =>
            {
                let k = self.ctx.sim.streams().faults.range(1, b.len() as u64 - 1) as usize;
                sometimes(&self.ctx.sim, "fault:contract-violation");
                self.ctx.short_reads.fetch_add(1, Ordering::Relaxed);
                self.ctx.flag("short-read");
                self.ctx.sim.trace().record_fmt(
                    Tag::Fault,
                    format_args!("read_at({offset}, {len}) short: {k} of {}", b.len()),
                );
                Ok(b.slice(..k))
            }
            r => r,
        };
        if let Ok(b) = &r {
            let mut c = self.ctx.cost();
            c.bytes_read += b.len() as u64;
            if let Some(op) = op {
                c.per_op.entry(op).or_default().1 += b.len() as u64;
                c.per_op_reads
                    .entry(op)
                    .or_default()
                    .push((offset, b.len() as u64));
            }
        }
        r
    }

    async fn current_size(&self) -> Result<Option<u64>> {
        if self.ctx.cfg.unpinned {
            let g = self.ctx.enter("current_size").await?;
            let r = self.current().map(|b| Some(b.len() as u64));
            g.done();
            return r;
        }
        self.inner.current_size().await
    }

    async fn close(&self) -> Result<()> {
        self.ctx.registry.update(self.id, |r| r.close_calls += 1);
        let g = self.ctx.enter("read.close").await?;
        let r = self.inner.close().await;
        g.done();
        if r.is_ok() {
            self.ctx.registry.update(self.id, |r| r.finished = true);
        }
        self.ctx.after("read.close", r)
    }
}

impl Drop for SimReadHandle {
    fn drop(&mut self) {
        self.ctx.registry.update(self.id, |r| r.dropped = true);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WState {
    Open,
    Closed,
    Aborted,
}

/// A write handle with faults, sticky errors, a state-machine checker of
/// the inner handle, and a record of what each close made durable.
pub struct SimWriteHandle {
    inner: Option<Box<dyn WriteHandle>>,
    ctx: Arc<SimCtx>,
    id: u64,
    path: String,
    mode: WriteMode,
    open_op: Option<u64>,
    /// The inner handle's state as far as its results tell.
    state: WState,
    /// A failure was reported to the caller: a well-behaved backend never
    /// makes the data durable after that (errors are sticky).
    poisoned: bool,
    accepted: Vec<u8>,
    opened_at: u64,
}

impl std::fmt::Debug for SimWriteHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SimWriteHandle")
            .field("id", &self.id)
            .field("path", &self.path)
            .field("state", &self.state)
            .finish()
    }
}

impl SimWriteHandle {
    /// The registry id.
    pub fn id(&self) -> u64 {
        self.id
    }

    fn inner(&mut self) -> &mut Box<dyn WriteHandle> {
        self.inner
            .as_mut()
            .expect("inner handle present until drop")
    }

    fn sticky(&self) -> Error {
        Error::new(ErrorKind::Io, "write handle failed earlier (sticky error)")
    }
}

#[fsfast_core::async_trait]
impl WriteHandle for SimWriteHandle {
    async fn write(&mut self, data: Bytes) -> Result<()> {
        if self.poisoned {
            return Err(self.sticky());
        }
        let ctx = self.ctx.clone();
        let g = match ctx.enter("write").await {
            Ok(g) => g,
            Err(e) => {
                self.poisoned = true;
                return Err(e);
            }
        };
        let state = self.state;
        let r = self.inner().write(data.clone()).await;
        g.done();
        if state != WState::Open && r.is_ok() {
            ctx.violation(format!(
                "write handle {} ({}): write after {state:?} returned Ok",
                self.id, self.path
            ));
        }
        if r.is_ok() {
            self.accepted.extend_from_slice(&data);
        }
        ctx.observe();
        let r = ctx.after("write", r);
        if r.is_err() {
            self.poisoned = true;
        }
        r
    }

    async fn flush(&mut self) -> Result<()> {
        if self.poisoned {
            return Err(self.sticky());
        }
        let ctx = self.ctx.clone();
        let g = ctx.enter("flush").await?;
        let r = self.inner().flush().await;
        g.done();
        ctx.observe();
        ctx.after("flush", r)
    }

    async fn close(&mut self) -> Result<()> {
        let ctx = self.ctx.clone();
        ctx.registry.update(self.id, |r| r.close_calls += 1);
        if self.poisoned && self.state == WState::Open {
            // A well-behaved backend discards the write.
            let _ = self.inner().abort().await;
            self.state = WState::Aborted;
            ctx.registry.update(self.id, |r| r.finished = true);
            ctx.observe();
            return Err(self.sticky());
        }
        let g = ctx.enter("close").await?;
        let state = self.state;
        let r = self.inner().close().await;
        g.done();
        match (state, &r) {
            (WState::Closed, Err(e)) => ctx.violation(format!(
                "write handle {} ({}): close after a successful close failed ({e}); close must be idempotent after success",
                self.id, self.path
            )),
            (WState::Aborted, Ok(())) => ctx.violation(format!(
                "write handle {} ({}): close after abort returned Ok",
                self.id, self.path
            )),
            _ => {}
        }
        if r.is_ok() && state == WState::Open {
            self.state = WState::Closed;
            ctx.registry.update(self.id, |r| r.finished = true);
            ctx.closes
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(CloseRec {
                    op: current_op().map(|o| o.id),
                    open_op: self.open_op,
                    path: self.path.clone(),
                    mode: self.mode,
                    data: self.accepted.clone(),
                    opened_at: self.opened_at,
                    on_drop: false,
                });
        }
        ctx.observe();
        ctx.after("close", r)
    }

    async fn abort(&mut self) -> Result<()> {
        let ctx = self.ctx.clone();
        let g = ctx.enter("abort").await?;
        let r = self.inner().abort().await;
        g.done();
        if r.is_ok() && self.state == WState::Open {
            self.state = WState::Aborted;
            ctx.registry.update(self.id, |r| r.finished = true);
        }
        ctx.observe();
        r
    }

    fn bytes_written(&self) -> u64 {
        self.inner
            .as_ref()
            .map(|w| w.bytes_written())
            .unwrap_or_default()
    }
}

impl Drop for SimWriteHandle {
    fn drop(&mut self) {
        // Drop the inner handle first (it may publish), then observe.
        let open = self.inner.is_some() && self.state == WState::Open;
        let target = crate::model::strip(&self.path);
        let before = self.ctx.versions.as_ref().map(|v| v.current(&target));
        drop(self.inner.take());
        self.ctx.registry.update(self.id, |r| r.dropped = true);
        self.ctx.observe();
        // A drop that published counts as a commit by the operation that
        // dropped it (a cancelled default method, or an explicit drop).
        let after = self.ctx.versions.as_ref().map(|v| v.current(&target));
        if open && before != after {
            self.ctx
                .closes
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(CloseRec {
                    op: current_op().map(|o| o.id).or(self.open_op),
                    open_op: self.open_op,
                    path: self.path.clone(),
                    mode: self.mode,
                    data: self.accepted.clone(),
                    opened_at: self.opened_at,
                    on_drop: true,
                });
        }
    }
}

/// Ground truth of a [`SimPartSink`]: what the service received and
/// applied.
#[derive(Debug, Default, Clone)]
pub struct SinkLog {
    /// `start` calls that reached the service.
    pub starts: u32,
    /// Upload attempts that reached the service, per part number.
    pub attempts: BTreeMap<u32, u32>,
    /// Faults injected per part number.
    pub injected: BTreeMap<u32, u32>,
    /// Last applied data per part number.
    pub applied: BTreeMap<u32, Bytes>,
}

/// A [`PartSink`] wrapper with faults, latency, throttling and a
/// ground-truth log (exactly-once and cost oracles).
pub struct SimPartSink<S> {
    inner: Arc<S>,
    ctx: Arc<SimCtx>,
    log: Mutex<SinkLog>,
}

impl<S> std::fmt::Debug for SimPartSink<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SimPartSink").finish_non_exhaustive()
    }
}

impl<S: PartSink> SimPartSink<S> {
    /// Wrap `inner`.
    pub fn new(inner: Arc<S>, ctx: Arc<SimCtx>) -> Self {
        SimPartSink {
            inner,
            ctx,
            log: Mutex::new(SinkLog::default()),
        }
    }

    /// The ground-truth log.
    pub fn log(&self) -> SinkLog {
        self.log.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn log_mut(&self) -> MutexGuard<'_, SinkLog> {
        self.log.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[fsfast_core::async_trait]
impl<S: PartSink> PartSink for SimPartSink<S> {
    type Outcome = S::Outcome;

    async fn start(&self) -> Result<()> {
        let g = self.ctx.enter("sink.start").await?;
        self.log_mut().starts += 1;
        let r = self.inner.start().await;
        g.done();
        self.ctx.after("sink.start", r)
    }

    async fn upload_part(&self, part_number: u32, data: Bytes) -> Result<S::Outcome> {
        let g = match self.ctx.enter("sink.part").await {
            Ok(g) => g,
            Err(e) => {
                *self.log_mut().injected.entry(part_number).or_default() += 1;
                return Err(e);
            }
        };
        *self.log_mut().attempts.entry(part_number).or_default() += 1;
        let r = self.inner.upload_part(part_number, data.clone()).await;
        g.done();
        if r.is_ok() {
            self.log_mut().applied.insert(part_number, data);
        }
        let r = self.ctx.after("sink.part", r);
        if r.is_err() {
            *self.log_mut().injected.entry(part_number).or_default() += 1;
        }
        r
    }
}
