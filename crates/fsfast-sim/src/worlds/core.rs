//! The core world (docs/DST_PLAN.md section 8.1, Phase 1): core's default
//! `FileSystem` method bodies driven by concurrent clients over a Phase 1
//! [`SimFs`] around `fsfast-memory`, with adversarial names, virtual large
//! objects, a second actor, and oracles against the version log
//! ([`crate::versions`]) instead of a full model.
//!
//! Each operation goes through one of two front ends, chosen per operation:
//! [`DefaultsFs`] (every provided method is core's default body, over the
//! fault-injecting primitives) or the `SimFs` itself (memory's overrides,
//! the control group). `put_file` and `get_file` always run core's default.
//!
//! Oracles (families 2, 3, 4, 6 and 8 of section 4.5):
//! * every byte a read returns as success is a slice of one version the
//!   path held during the operation (`cat_file`, `cat_ranges`, `read_at`,
//!   `read_ranges`, the file `get_file` wrote, the bytes `cp_file` and
//!   `mv_file` committed); virtual objects are checked against their
//!   generator;
//! * `put_file` commits exactly the local file; a failed or cancelled
//!   `get_file` leaves the local file absent or unchanged (its contract:
//!   "a partially written local file is removed on failure"); a failed or
//!   cancelled upload or copy publishes no truncated copy;
//! * `makedirs(exist_ok=True)` never fails because the directory exists;
//!   `touch(truncate=False)` never truncates an existing file;
//! * concurrent appenders that all report success all keep their bytes;
//! * no read handle is left open at quiescence; the inner write handles
//!   follow the state machine ([`crate::handles`]);
//! * in fault-free, cancellation-free seeds a read moves exactly the bytes
//!   asked for, and no single default operation buffers more than the
//!   world's memory budget outside it (cost).
//!
//! Known findings (docs/dst/phase1-candidates.md) are counted as
//! `finding:<tag>` and do not fail the `core` world, so swarms keep
//! exploring; the `core-strict` world runs the same seeds and fails on
//! them, which gives each finding a replay line.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use bytes::Bytes;
use fsfast_core::{
    ByteRange, Error, FileInfo, FileSystem, FindOptions, IoHints, ReadHandle, ReadOptions,
    WriteHandle, WriteMode, WriteOptions,
};
use fsfast_memory::MemoryFileSystem;
use futures::FutureExt;

use crate::cover::{self, Cover, FAULT_CLASSES, sometimes};
use crate::defaults::{DefaultsFs, ProbedLocalIo};
use crate::handles::{CapsMask, SimConfig, SimCtx};
use crate::model::{Mode, RangeSpec, strip};
use crate::names::{NameRules, key_space};
use crate::rng::SimRng;
use crate::sched::{OpContext, PerturbConfig};
use crate::simfs::SimFs;
use crate::trace::Tag;
use crate::versions::Versions;
use crate::vobj::{BOUNDARY_SIZES, VObj};
use crate::world::{Body, Sim, WorldSpec};

/// The world registration (known findings counted, not failed).
pub const WORLD: WorldSpec = WorldSpec {
    name: "core",
    about: "core default FileSystem bodies over Phase 1 SimFs(memory): version-log oracles, names, vobjs, second actor",
    body,
};

/// The same world, failing on known findings (replay lines for them).
pub const WORLD_STRICT: WorldSpec = WorldSpec {
    name: "core-strict",
    about: "the core world, failing on known findings too",
    body: body_strict,
};

fn body(sim: Sim) -> Body {
    Box::pin(run(sim, false))
}

fn body_strict(sim: Sim) -> Body {
    Box::pin(run(sim, true))
}

/// Tags of open findings (docs/dst/phase1-candidates.md). The tags of
/// fixed findings (`makedirs-race`: F-p1-006, `memory-append-lost`:
/// F-p1-008) are not listed, so the base world fails on a regression.
/// `unpinned-short-read-accepted` stays: F-p1-003 fixed the copies, the
/// `cat_file`/`cat_ranges` defaults over an unpinned handle are untriaged.
pub const KNOWN: &[&str] = &[
    "short-read-accepted",
    "unpinned-short-read-accepted",
    "touch-truncates-existing",
    "copy-cancel-publishes-partial",
    "get-file-unbudgeted",
];

/// Counters this world declares (so zeros show in the report).
const COUNTERS: &[&str] = &[
    "mv:copied-not-removed",
    "unpinned-short-read",
    "append-race",
    "get-file:cancelled",
    "put-file:cancelled",
    "vobj:read",
    "unpinned-torn-read",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Info,
    Exists,
    Ls,
    Find,
    Cat,
    CatRanges,
    Pipe,
    Rm,
    RmMany,
    Mkdir,
    Makedirs,
    Rmdir,
    Cp,
    Mv,
    Touch,
    Put,
    Get,
    LocalSet,
    OpenRead,
    ReadAt,
    ReadRanges,
    CloseRead,
    OpenWrite,
    Write,
    Flush,
    Close,
    Abort,
    Drop,
    VCat,
    VRanges,
}

const KINDS: [Kind; 30] = [
    Kind::Info,
    Kind::Exists,
    Kind::Ls,
    Kind::Find,
    Kind::Cat,
    Kind::CatRanges,
    Kind::Pipe,
    Kind::Rm,
    Kind::RmMany,
    Kind::Mkdir,
    Kind::Makedirs,
    Kind::Rmdir,
    Kind::Cp,
    Kind::Mv,
    Kind::Touch,
    Kind::Put,
    Kind::Get,
    Kind::LocalSet,
    Kind::OpenRead,
    Kind::ReadAt,
    Kind::ReadRanges,
    Kind::CloseRead,
    Kind::OpenWrite,
    Kind::Write,
    Kind::Flush,
    Kind::Close,
    Kind::Abort,
    Kind::Drop,
    Kind::VCat,
    Kind::VRanges,
];

/// One seed's configuration.
#[derive(Debug, Clone)]
struct Swarm {
    clients: usize,
    ops: usize,
    weights: Vec<u32>,
    cfg: SimConfig,
    perturb: PerturbConfig,
    defaults_prob: f64,
    cancel_prob: f64,
    cancel_max: u64,
    data_max: u64,
    actor_ops: usize,
    append_race: bool,
    local_yields: bool,
    adversarial: f64,
    dirs: usize,
    files: usize,
    budget: u64,
}

impl Swarm {
    fn draw(sim: &Sim) -> Swarm {
        let r = &sim.streams().swarm;
        let rc = sim.cfg();
        let clients = (r.range(1, 4) as usize).min(rc.max_clients.unwrap_or(usize::MAX));
        let ops = (r.range(4, 50) as usize).min(rc.max_ops.unwrap_or(usize::MAX));
        let mut weights: Vec<u32> = KINDS
            .iter()
            .map(|_| {
                if r.chance(0.75) {
                    r.range(1, 10) as u32
                } else {
                    0
                }
            })
            .collect();
        weights[6] = weights[6].max(2); // pipe: something to read
        let faulty = !rc.no_faults && r.chance(0.6);
        let p = |xs: &[f64]| if faulty { *r.pick(xs) } else { 0.0 };
        let request_size = *r.pick(&[1usize, 3, 4, 8, 16, 64]);
        let max_concurrency = *r.pick(&[1usize, 2, 4, 16]);
        let cfg = SimConfig {
            before: p(&[0.0, 0.02, 0.1, 0.2]),
            after: p(&[0.0, 0.02, 0.1]),
            latency: (
                *r.pick(&[0.0, 0.0, 0.3, 0.8]),
                Duration::from_millis(*r.pick(&[1, 20, 500])),
            ),
            stall: (p(&[0.0, 0.0, 0.01]), Duration::from_secs(3600)),
            capacity: if faulty && r.chance(0.3) {
                Some((r.range(1, 4) as usize, 0.5))
            } else {
                None
            },
            partial_batch: p(&[0.0, 0.3]),
            short_read: p(&[0.0, 0.0, 0.05, 0.2]),
            unpinned: r.chance(0.3),
            mask: CapsMask {
                append: r.chance(0.2),
                atomic_rename: r.chance(0.5),
                conditional_create: r.chance(0.2),
            },
            hints: Some(IoHints {
                request_size,
                max_concurrency,
                coalesce_gap: *r.pick(&[0u64, 2, 16]),
                max_coalesced: *r.pick(&[4u64, 32, 1 << 20]),
            }),
            background_faults: false,
        };
        let perturb = PerturbConfig {
            delay_prob: *r.pick(&[0.0, 0.1, 0.3, 0.6]),
            max_delays: r.range(1, 4) as u32,
            panic_at: None,
            max_blocking_yields: r.range(0, 3) as u32,
        };
        Swarm {
            clients,
            ops,
            weights,
            cfg,
            perturb,
            defaults_prob: *r.pick(&[0.5, 0.8, 1.0]),
            cancel_prob: *r.pick(&[0.0, 0.0, 0.05, 0.2]),
            cancel_max: *r.pick(&[3u64, 8, 20, 60]),
            data_max: *r.pick(&[0u64, 8, 48, 200]),
            actor_ops: *r.pick(&[0usize, 0, 4, 16]),
            append_race: r.chance(0.3),
            local_yields: r.chance(0.5),
            adversarial: *r.pick(&[0.0, 0.5, 0.9]),
            dirs: r.range(1, 2) as usize,
            files: r.range(1, 3) as usize,
            budget: 2 * request_size as u64,
        }
    }
}

type Mem = SimFs<MemoryFileSystem>;

struct World {
    sim: Sim,
    strict: bool,
    mem: MemoryFileSystem,
    direct: Arc<Mem>,
    defaults: DefaultsFs<Mem>,
    ctx: Arc<SimCtx>,
    versions: Arc<Versions>,
    cover: Arc<Cover>,
    dirs: Vec<String>,
    files: Vec<String>,
    vobjs: Vec<(String, VObj)>,
    swarm: Swarm,
    pinned: bool,
    findings: Mutex<BTreeMap<String, u64>>,
}

impl World {
    /// Report an oracle violation: a known finding (counted; a failure in
    /// the strict world) or an unknown one (always a failure).
    fn violation(&self, tag: &str, msg: String) {
        let known = KNOWN.contains(&tag);
        self.sim
            .trace()
            .record_str(Tag::Note, &format!("violation [{tag}] {msg}"));
        if known {
            sometimes(&self.sim, &format!("finding:{tag}"));
            *self
                .findings
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .entry(tag.to_owned())
                .or_default() += 1;
            if self.strict {
                self.sim.fail(format!("[{tag}] {msg}"));
            }
        } else {
            self.sim.fail(format!("[{tag}] {msg}"));
        }
    }

    /// Whether `d` is the range `resolve` of one version of `path` during
    /// the call or, on an unpinned substrate, a torn read across versions
    /// (counted as `unpinned-torn-read`; see docs/dst/phase1-candidates.md).
    fn read_ok(
        &self,
        path: &str,
        t0: u64,
        t1: u64,
        d: &[u8],
        resolve: impl Fn(u64) -> (u64, u64) + Copy,
    ) -> bool {
        if self.versions.matches_slice(path, t0, t1, d, resolve) {
            return true;
        }
        if !self.pinned && self.versions.matches_torn(path, t0, t1, d, resolve) {
            sometimes(&self.sim, "unpinned-torn-read");
            return true;
        }
        false
    }

    fn fs(&self, def: bool) -> &dyn FileSystem {
        if def { &self.defaults } else { &*self.direct }
    }
}

/// A snapshot of every file of `mem` (synchronous: memory's calls do not
/// yield, so `now_or_never` always resolves).
fn snapshot_of(mem: &MemoryFileSystem) -> Option<BTreeMap<String, Bytes>> {
    let all = FindOptions {
        maxdepth: None,
        withdirs: false,
    };
    let list = mem.find("", &all).now_or_never()?.ok()?;
    let mut out = BTreeMap::new();
    for i in list {
        let d = mem
            .cat_file(&i.name, ByteRange::Full)
            .now_or_never()?
            .ok()?;
        out.insert(i.name, d);
    }
    Some(out)
}

async fn run(sim: Sim, strict: bool) {
    cover::declare(&sim, FAULT_CLASSES);
    cover::declare(&sim, COUNTERS);
    let swarm = Swarm::draw(&sim);
    sim.set_perturb(swarm.perturb);
    sim.trace()
        .record_fmt(Tag::Note, format_args!("swarm {swarm:?}"));
    let mem = MemoryFileSystem::new_isolated();
    let obs = mem.clone();
    let versions = Versions::new(Arc::new(move || snapshot_of(&obs)));
    let cover = Cover::new(sim.clone());
    sim.localio().set_yields(swarm.local_yields);
    ProbedLocalIo::new(sim.localio().clone(), cover.clone()).install_for_world();
    let ctx = SimCtx::new(
        sim.clone(),
        swarm.cfg,
        cover.clone(),
        Some(versions.clone()),
        None,
    );
    let names = SimRng::new(crate::rng::derive(sim.seed(), "names"));
    let (dirs, files) = key_space(
        &names,
        NameRules::MEMORY,
        swarm.dirs,
        swarm.files,
        swarm.adversarial,
    );
    let mut simfs = SimFs::phase1(mem.clone(), ctx.clone());
    let mut vobjs = Vec::new();
    for (i, size) in [*names.pick(&BOUNDARY_SIZES), *names.pick(&BOUNDARY_SIZES)]
        .into_iter()
        .enumerate()
    {
        let p = format!("/virtual/v{i}");
        let o = VObj {
            seed: names.next_u64(),
            size,
        };
        simfs = simfs.with_vobj(&p, o);
        vobjs.push((p, o));
    }
    let direct = Arc::new(simfs);
    let w = Arc::new(World {
        sim: sim.clone(),
        strict,
        mem: mem.clone(),
        defaults: DefaultsFs::new(direct.clone()),
        direct,
        ctx: ctx.clone(),
        versions: versions.clone(),
        cover,
        dirs,
        files,
        vobjs,
        pinned: !swarm.cfg.unpinned,
        swarm: swarm.clone(),
        findings: Mutex::new(BTreeMap::new()),
    });
    for c in 0..swarm.clients {
        if let Err(e) = fsfast_core::localio::create_dir_all(format!("/local/c{c}")).await {
            sim.fail(format!("setting up the local disk: {e}"));
        }
    }
    // The second actor: another process mutating the same paths between
    // the clients' steps (concurrent mutation class).
    let actor = {
        let w = w.clone();
        let r = sim.streams().workload.fork();
        let d = sim.streams().data.fork();
        fsfast_core::task::spawn(async move { second_actor(&w, r, d).await })
    };
    let mut tasks = Vec::new();
    for c in 0..swarm.clients {
        let work = sim.streams().workload.fork();
        let data = sim.streams().data.fork();
        let w = w.clone();
        tasks.push(fsfast_core::task::spawn(async move {
            Client::new(c, work, data).run(&w).await;
        }));
    }
    for (c, t) in tasks.into_iter().enumerate() {
        if let Err(e) = t.await {
            let msg = if e.is_panic() {
                crate::world::panic_message(&*e.into_panic())
            } else {
                e.to_string()
            };
            sim.fail(format!("client {c} task failed: {msg}"));
        }
    }
    if let Err(e) = actor.await {
        sim.fail(format!("second actor failed: {e}"));
    }
    if swarm.append_race {
        append_race(&w).await;
    }
    end_checks(&w);
}

async fn second_actor(w: &World, r: SimRng, d: SimRng) {
    for _ in 0..w.swarm.actor_ops {
        for _ in 0..r.range(1, 20) {
            tokio::task::yield_now().await;
        }
        let p = r.pick(&w.files).clone();
        let cur = w.versions.current(&p);
        let res = match (r.below(4), cur) {
            (0, Some(c)) if !c.is_empty() => {
                let n = r.below(c.len() as u64) as usize;
                w.mem
                    .pipe_file(&p, c.slice(..n), &WriteOptions::default())
                    .await
            }
            (1, Some(c)) => {
                let mut v = c.to_vec();
                v.extend(d.bytes(r.range(1, 16) as usize));
                w.mem
                    .pipe_file(&p, Bytes::from(v), &WriteOptions::default())
                    .await
            }
            (2, Some(_)) => w.mem.rm_file(&p).await,
            _ => {
                let n = r.range(0, w.swarm.data_max.max(1));
                w.mem
                    .pipe_file(
                        &p,
                        Bytes::from(d.bytes(n as usize)),
                        &WriteOptions::default(),
                    )
                    .await
            }
        };
        w.versions.observe();
        if res.is_ok() {
            sometimes(&w.sim, "fault:concurrent-mutation");
        }
        w.sim
            .trace()
            .record_fmt(Tag::Note, format_args!("actor {p:?} -> {:?}", res.is_ok()));
    }
}

/// Concurrent appenders on one existing file, all closing successfully:
/// every one's bytes must survive (memory append data loss, candidate 5).
async fn append_race(w: &Arc<World>) {
    sometimes(&w.sim, "append-race");
    let p = format!("/append-race-{}", w.sim.next_id());
    if let Err(e) = w
        .mem
        .pipe_file(&p, Bytes::from_static(b"base:"), &WriteOptions::default())
        .await
    {
        w.sim.fail(format!("append race setup: {e}"));
        return;
    }
    w.versions.observe();
    let k = 2 + w.sim.streams().workload.below(2) as u8;
    let mut tasks = Vec::new();
    for i in 0..k {
        let w = w.clone();
        let p = p.clone();
        let yields = w.sim.streams().schedule.range(0, 4);
        tasks.push(fsfast_core::task::spawn(async move {
            let data = vec![0xA0 + i; 4 + i as usize];
            let opts = WriteOptions::default().with_mode(WriteMode::Append);
            let mut h = match w.mem.open_write(&p, &opts).await {
                Ok(h) => h,
                Err(e) => return (data, Err(e)),
            };
            let r = h.write(Bytes::from(data.clone())).await;
            for _ in 0..yields {
                tokio::task::yield_now().await;
            }
            let r = match r {
                Ok(()) => h.close().await,
                Err(e) => Err(e),
            };
            w.versions.observe();
            (data, r)
        }));
    }
    let mut closed = Vec::new();
    for t in tasks {
        match t.await {
            Ok((data, Ok(()))) => closed.push(data),
            Ok((_, Err(e))) => w
                .sim
                .trace()
                .record_fmt(Tag::Note, format_args!("appender failed: {e}")),
            Err(e) => w.sim.fail(format!("appender task: {e}")),
        }
    }
    let fin = w.versions.current(&p).unwrap_or_default();
    for d in closed {
        let n = fin.windows(d.len()).filter(|x| *x == &d[..]).count();
        if n != 1 {
            w.violation(
                "memory-append-lost",
                format!(
                    "{p}: an appender's close() returned Ok but its {} bytes {:02x?} appear {n} times in the final content {:02x?}",
                    d.len(),
                    d,
                    &fin[..]
                ),
            );
        }
    }
}

fn end_checks(w: &World) {
    for v in w.ctx.violations() {
        w.violation("write-handle-state-machine", v);
    }
    for (id, rec) in w.ctx.registry.live() {
        if rec.kind == crate::handles::HandleKind::Read {
            w.violation(
                "read-handle-leak",
                format!("read handle {id} on {:?} (opened by op {:?}) neither closed nor dropped at the end", rec.path, rec.open_op),
            );
        }
    }
    let c = w.ctx.cost().clone();
    w.sim.trace().record_fmt(
        Tag::Note,
        format_args!(
            "cost: calls {:?} read {} of {} requested, read in flight peak {}, primitives in flight peak {}",
            c.calls, c.bytes_read, c.bytes_requested, c.read_inflight_peak, c.inflight_peak
        ),
    );
    let f = w.findings.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if !f.is_empty() {
        w.sim
            .trace()
            .record_fmt(Tag::Note, format_args!("known findings {f:?}"));
    }
}

/// One operation of a client.
#[derive(Debug, Clone)]
enum Op {
    Info(String),
    Exists(String, bool),
    Ls(String),
    Find(String, Option<usize>, bool, bool),
    Cat(String, RangeSpec, bool),
    CatRanges(String, Vec<(u64, u64)>, bool),
    Pipe(String, Vec<u8>, Mode, bool),
    Rm(String),
    RmMany(Vec<String>, bool),
    Mkdir(String, bool),
    Makedirs(String, bool, bool),
    Rmdir(String),
    Cp(String, String, bool),
    Mv(String, String, bool),
    Touch(String, bool, bool),
    Put(String, String, Mode),
    Get(String, String),
    LocalSet(String, Vec<u8>),
    OpenRead(String, u64),
    ReadAt(u64, u64, u64),
    ReadRanges(u64, Vec<(u64, u64)>),
    CloseRead(u64),
    OpenWrite(String, Mode, u64),
    Write(u64, Vec<u8>),
    Flush(u64),
    Close(u64),
    Abort(u64),
    Drop(u64),
    VCat(usize, u64, u64),
    VRanges(usize, Vec<(u64, u64)>),
}

impl Op {
    fn kind(&self) -> &'static str {
        match self {
            Op::Info(_) => "info",
            Op::Exists(..) => "exists",
            Op::Ls(_) => "ls",
            Op::Find(..) => "find",
            Op::Cat(..) => "cat_file",
            Op::CatRanges(..) => "cat_ranges",
            Op::Pipe(..) => "pipe_file",
            Op::Rm(_) => "rm_file",
            Op::RmMany(..) => "rm_files",
            Op::Mkdir(..) => "mkdir",
            Op::Makedirs(..) => "makedirs",
            Op::Rmdir(_) => "rmdir",
            Op::Cp(..) => "cp_file",
            Op::Mv(..) => "mv_file",
            Op::Touch(..) => "touch",
            Op::Put(..) => "put_file",
            Op::Get(..) => "get_file",
            Op::LocalSet(..) => "local_set",
            Op::OpenRead(..) => "open_read",
            Op::ReadAt(..) => "read_at",
            Op::ReadRanges(..) => "read_ranges",
            Op::CloseRead(_) => "close_read",
            Op::OpenWrite(..) => "open_write",
            Op::Write(..) => "write",
            Op::Flush(_) => "flush",
            Op::Close(_) => "close",
            Op::Abort(_) => "abort",
            Op::Drop(_) => "drop",
            Op::VCat(..) => "vobj_cat",
            Op::VRanges(..) => "vobj_ranges",
        }
    }

    /// Whether the operation went through the defaults front end (its
    /// cancellation points are core's default body's).
    fn via_defaults(&self) -> bool {
        match self {
            Op::Exists(.., d)
            | Op::Find(.., d)
            | Op::Cat(.., d)
            | Op::CatRanges(.., d)
            | Op::Pipe(.., d)
            | Op::RmMany(.., d)
            | Op::Makedirs(.., d)
            | Op::Cp(.., d)
            | Op::Mv(.., d)
            | Op::Touch(.., d) => *d,
            Op::Put(..) | Op::Get(..) | Op::VCat(..) | Op::VRanges(..) => true,
            _ => false,
        }
    }
}

/// What an operation returned.
#[derive(Debug)]
enum Res {
    Unit,
    Bool(bool),
    Data(Bytes),
    DataVec(Vec<Bytes>),
    Infos(Vec<FileInfo>),
    Multi(Vec<fsfast_core::Result<()>>),
    Err(Error),
}

fn res<T>(r: fsfast_core::Result<T>, f: impl FnOnce(T) -> Res) -> Res {
    match r {
        Ok(v) => f(v),
        Err(e) => Res::Err(e),
    }
}

fn mode_opts(m: Mode) -> WriteOptions {
    WriteOptions::default().with_mode(match m {
        Mode::Overwrite => WriteMode::Overwrite,
        Mode::CreateNew => WriteMode::CreateNew,
        Mode::Append => WriteMode::Append,
    })
}

fn byte_range(r: RangeSpec) -> ByteRange {
    match r {
        RangeSpec::Full => ByteRange::Full,
        RangeSpec::Bounded(start, end) => ByteRange::Bounded { start, end },
        RangeSpec::From(s) => ByteRange::From(s),
        RangeSpec::Suffix(n) => ByteRange::Suffix(n),
    }
}

/// A read handle and the versions it may be pinned to.
struct ReadH {
    id: u64,
    h: Arc<dyn ReadHandle>,
    path: String,
    candidates: Vec<Bytes>,
    /// When the open started (unpinned reads may see any later version).
    opened: u64,
    /// `size()` at open (default `read_ranges` clamps to it).
    size: u64,
}

impl ReadH {
    /// The versions a read on this handle during `[_, t1]` may return.
    fn versions(&self, w: &World, t1: u64) -> Vec<Bytes> {
        if w.pinned {
            self.candidates.clone()
        } else {
            w.versions
                .during(&self.path, self.opened, t1)
                .into_iter()
                .flatten()
                .collect()
        }
    }

    /// Whether `d` is `v[s..e]` with the end clamped to the version's
    /// length or to the stale `size()` of an unpinned handle.
    fn fits(&self, v: &Bytes, s: u64, e: u64, d: &[u8]) -> bool {
        let piece = |n: u64| {
            let st = s.min(n);
            let en = e.min(n).max(st);
            v.get(st as usize..en as usize) == Some(d)
        };
        let n = v.len() as u64;
        piece(n) || piece(n.min(self.size))
    }
}

struct Client {
    idx: usize,
    work: SimRng,
    data: SimRng,
    reads: Vec<ReadH>,
    writes: Vec<(u64, Box<dyn WriteHandle>)>,
    /// Whether the source or target of the current cp/mv was a directory
    /// when the call started (memory lets one path be a file and a
    /// directory; such copies are out of this oracle's scope).
    src_was_dir: bool,
}

impl Client {
    fn new(idx: usize, work: SimRng, data: SimRng) -> Self {
        Client {
            idx,
            work,
            data,
            reads: Vec::new(),
            writes: Vec::new(),
            src_was_dir: false,
        }
    }

    fn file(&self, w: &World) -> String {
        let p = self.work.pick(&w.files).clone();
        match self.work.below(8) {
            0 => format!("{p}/"),
            1 => p.trim_start_matches('/').to_owned(),
            _ => p,
        }
    }

    fn any(&self, w: &World) -> String {
        if self.work.chance(0.25) {
            match self.work.below(3) {
                0 => "".to_owned(),
                _ => self.work.pick(&w.dirs).clone(),
            }
        } else {
            self.file(w)
        }
    }

    fn local(&self) -> String {
        format!("/local/c{}/f{}", self.idx, self.work.below(3))
    }

    fn bytes(&self, w: &World) -> Vec<u8> {
        let n = self.work.range(0, w.swarm.data_max);
        self.data.bytes(n as usize)
    }

    fn mode(&self) -> Mode {
        *self.work.pick(&[
            Mode::Overwrite,
            Mode::Overwrite,
            Mode::CreateNew,
            Mode::Append,
        ])
    }

    fn off(&self, w: &World) -> u64 {
        self.work.range(0, w.swarm.data_max + 8)
    }

    fn range(&self, w: &World) -> RangeSpec {
        match self.work.below(4) {
            0 => RangeSpec::Full,
            1 => RangeSpec::Bounded(self.off(w), self.off(w)),
            2 => RangeSpec::From(self.off(w)),
            _ => RangeSpec::Suffix(self.off(w)),
        }
    }

    fn def(&self, w: &World) -> bool {
        self.work.chance(w.swarm.defaults_prob)
    }

    fn vrange(&self, o: &VObj) -> (u64, u64) {
        // Around the 2^31 / 2^32 boundaries, the start or the end.
        let anchor = *self
            .work
            .pick(&[0, 1u64 << 31, 1 << 32, o.size.saturating_sub(64), o.size]);
        let s = anchor.saturating_sub(self.work.below(48)).min(o.size + 4);
        (s, s + self.work.range(0, 96))
    }

    fn next(&self, w: &World) -> Op {
        let mut kind = KINDS[self.work.weighted(&w.swarm.weights)];
        if matches!(kind, Kind::ReadAt | Kind::ReadRanges | Kind::CloseRead)
            && self.reads.is_empty()
        {
            kind = Kind::OpenRead;
        }
        if matches!(
            kind,
            Kind::Write | Kind::Flush | Kind::Close | Kind::Abort | Kind::Drop
        ) && self.writes.is_empty()
        {
            kind = Kind::OpenWrite;
        }
        let pick_r = || self.reads[self.work.below(self.reads.len() as u64) as usize].id;
        let pick_w = || self.writes[self.work.below(self.writes.len() as u64) as usize].0;
        match kind {
            Kind::Info => Op::Info(self.any(w)),
            Kind::Exists => Op::Exists(self.any(w), self.def(w)),
            Kind::Ls => Op::Ls(self.any(w)),
            Kind::Find => Op::Find(
                self.any(w),
                *self.work.pick(&[None, Some(1), Some(2)]),
                self.work.chance(0.5),
                self.def(w),
            ),
            Kind::Cat => Op::Cat(self.file(w), self.range(w), self.def(w)),
            Kind::CatRanges => Op::CatRanges(
                self.file(w),
                (0..self.work.range(1, 4))
                    .map(|_| (self.off(w), self.off(w)))
                    .collect(),
                self.def(w),
            ),
            Kind::Pipe => Op::Pipe(self.file(w), self.bytes(w), self.mode(), self.def(w)),
            Kind::Rm => Op::Rm(self.file(w)),
            Kind::RmMany => Op::RmMany(
                (0..self.work.range(1, 4)).map(|_| self.file(w)).collect(),
                self.def(w),
            ),
            Kind::Mkdir => Op::Mkdir(self.any(w), self.work.chance(0.5)),
            Kind::Makedirs => Op::Makedirs(self.any(w), self.work.chance(0.7), self.def(w)),
            Kind::Rmdir => Op::Rmdir(self.any(w)),
            Kind::Cp => Op::Cp(self.file(w), self.file(w), self.def(w)),
            Kind::Mv => Op::Mv(self.file(w), self.file(w), self.def(w)),
            Kind::Touch => Op::Touch(self.file(w), self.work.chance(0.4), self.def(w)),
            Kind::Put => Op::Put(self.local(), self.file(w), self.mode()),
            Kind::Get => Op::Get(self.file(w), self.local()),
            Kind::LocalSet => Op::LocalSet(self.local(), self.bytes(w)),
            Kind::OpenRead => Op::OpenRead(self.file(w), w.sim.next_id()),
            Kind::ReadAt => Op::ReadAt(pick_r(), self.off(w), self.work.range(0, 40)),
            Kind::ReadRanges => Op::ReadRanges(
                pick_r(),
                (0..self.work.range(1, 4))
                    .map(|_| (self.off(w), self.off(w)))
                    .collect(),
            ),
            Kind::CloseRead => Op::CloseRead(pick_r()),
            Kind::OpenWrite => Op::OpenWrite(self.file(w), self.mode(), w.sim.next_id()),
            Kind::Write => Op::Write(pick_w(), self.bytes(w)),
            Kind::Flush => Op::Flush(pick_w()),
            Kind::Close => Op::Close(pick_w()),
            Kind::Abort => Op::Abort(pick_w()),
            Kind::Drop => Op::Drop(pick_w()),
            Kind::VCat => {
                let i = self.work.below(w.vobjs.len() as u64) as usize;
                let (s, e) = self.vrange(&w.vobjs[i].1);
                Op::VCat(i, s, e)
            }
            Kind::VRanges => {
                let i = self.work.below(w.vobjs.len() as u64) as usize;
                let o = w.vobjs[i].1;
                Op::VRanges(
                    i,
                    (0..self.work.range(1, 4))
                        .map(|_| self.vrange(&o))
                        .collect(),
                )
            }
        }
    }

    async fn run(mut self, w: &World) {
        for _ in 0..w.swarm.ops {
            let op = self.next(w);
            let cancel =
                !matches!(op, Op::Drop(_)) && w.sim.streams().schedule.chance(w.swarm.cancel_prob);
            let cancel_at = cancel.then(|| w.sim.streams().schedule.range(0, w.swarm.cancel_max));
            self.call(w, op, cancel_at).await;
        }
        while let Some((h, _)) = self.writes.last() {
            let h = *h;
            self.call(w, Op::Drop(h), None).await;
        }
        while let Some(r) = self.reads.last() {
            let h = r.id;
            // Retried until it succeeds: the end state must have no open
            // read handle (leak oracle).
            for _ in 0..50 {
                self.call(w, Op::CloseRead(h), None).await;
                if !self.reads.iter().any(|r| r.id == h) {
                    break;
                }
            }
            self.reads.retain(|r| r.id != h);
        }
    }

    async fn call(&mut self, w: &World, op: Op, cancel_at: Option<u64>) {
        let sim = &w.sim;
        let id = sim.next_id();
        let kind = op.kind();
        let defaults = op.via_defaults();
        sim.trace()
            .record_fmt(Tag::OpStart, format_args!("c{} op {id} {op:?}", self.idx));
        sim.stats_mut().ops += 1;
        // Reporting kind: core default bodies are reported under their
        // method name, the control group under `direct:<name>`.
        let report_kind = if defaults {
            kind.to_owned()
        } else {
            format!("direct:{kind}")
        };
        w.cover.begin(id, &report_kind);
        let local_before = match &op {
            Op::Get(_, l) | Op::Put(l, ..) => sim.localio().file(l),
            _ => None,
        };
        self.src_was_dir = match &op {
            Op::Cp(s, t, _) | Op::Mv(s, t, _) => is_dir(&w.mem, s) || is_dir(&w.mem, t),
            _ => false,
        };
        let t0 = w.versions.now();
        let ctx = OpContext {
            id,
            after_effect_ok: true,
            faults_ok: true,
        };
        let r = {
            let fut = self.exec(w, &op);
            sim.op(ctx, cancel_at, fut).await
        };
        let t1 = w.versions.now();
        let cancelled = r.value.is_none();
        w.cover.end(id, cancelled, r.inner_polls);
        {
            let mut st = sim.stats_mut();
            let e = st.per_kind.entry(report_kind).or_default();
            e.0 = e.0.max(r.inner_polls);
            if cancelled {
                e.1.push(r.polls);
                st.cancelled += 1;
            }
        }
        if cancelled {
            sometimes(sim, "fault:cancellation");
            sim.trace()
                .record_fmt(Tag::OpEnd, format_args!("op {id} cancelled"));
            // A handle that the cancelled operation would have produced is
            // gone; one it consumed (drop) was consumed.
            self.check_cancelled(w, id, &op, t0, t1, local_before);
            return;
        }
        let (out, newh) = r.value.expect("not cancelled");
        sim.trace()
            .record_fmt(Tag::OpEnd, format_args!("op {id} -> {}", summary(&out)));
        match newh {
            Some(NewH::Read(h)) => {
                if let Op::OpenRead(p, hid) = &op {
                    let canon = strip(p);
                    let size = h.size();
                    let candidates = w
                        .versions
                        .during(&canon, t0, t1)
                        .into_iter()
                        .flatten()
                        .filter(|v| v.len() as u64 == size)
                        .collect();
                    self.reads.push(ReadH {
                        id: *hid,
                        h,
                        path: canon,
                        candidates,
                        opened: t0,
                        size,
                    });
                }
            }
            Some(NewH::Write(h)) => {
                if let Op::OpenWrite(_, _, hid) = &op {
                    self.writes.push((*hid, h));
                }
            }
            None => {}
        }
        match (&op, &out) {
            (Op::CloseRead(h), Res::Unit) => self.reads.retain(|r| r.id != *h),
            (Op::Drop(h), _) => self.writes.retain(|(x, _)| x != h),
            _ => {}
        }
        self.check(w, id, &op, &out, t0, t1, local_before);
    }

    fn exec<'a>(
        &'a mut self,
        w: &'a World,
        op: &'a Op,
    ) -> impl std::future::Future<Output = (Res, Option<NewH>)> + Send + 'a {
        let read = match op {
            Op::ReadAt(h, ..) | Op::ReadRanges(h, _) | Op::CloseRead(h) => {
                self.reads.iter().find(|r| r.id == *h).map(|r| r.h.clone())
            }
            _ => None,
        };
        let write = match op {
            Op::Write(h, _) | Op::Flush(h) | Op::Close(h) | Op::Abort(h) | Op::Drop(h) => {
                self.writes.iter().position(|(x, _)| x == h).map(|i| {
                    if matches!(op, Op::Drop(_)) {
                        Err(self.writes.remove(i).1)
                    } else {
                        Ok(i)
                    }
                })
            }
            _ => None,
        };
        let writes = &mut self.writes;
        async move {
            let none = |r: Res| (r, None);
            match op {
                Op::Info(p) => none(res(w.direct.info(p).await, |i| Res::Infos(vec![i]))),
                Op::Exists(p, d) => none(res(w.fs(*d).exists(p).await, Res::Bool)),
                Op::Ls(p) => none(res(w.direct.ls(p).await, Res::Infos)),
                Op::Find(p, maxdepth, withdirs, d) => {
                    let o = FindOptions {
                        maxdepth: *maxdepth,
                        withdirs: *withdirs,
                    };
                    none(res(w.fs(*d).find(p, &o).await, Res::Infos))
                }
                Op::Cat(p, r, d) => {
                    none(res(w.fs(*d).cat_file(p, byte_range(*r)).await, Res::Data))
                }
                Op::CatRanges(p, rs, d) => {
                    let rs: Vec<_> = rs.iter().map(|(s, e)| *s..*e).collect();
                    none(res(w.fs(*d).cat_ranges(p, &rs).await, Res::DataVec))
                }
                Op::Pipe(p, data, m, d) => none(res(
                    w.fs(*d)
                        .pipe_file(p, Bytes::from(data.clone()), &mode_opts(*m))
                        .await,
                    |()| Res::Unit,
                )),
                Op::Rm(p) => none(res(w.direct.rm_file(p).await, |()| Res::Unit)),
                Op::RmMany(ps, d) => none(Res::Multi(w.fs(*d).rm_files(ps).await)),
                Op::Mkdir(p, parents) => {
                    none(res(w.direct.mkdir(p, *parents).await, |()| Res::Unit))
                }
                Op::Makedirs(p, ok, d) => {
                    none(res(w.fs(*d).makedirs(p, *ok).await, |()| Res::Unit))
                }
                Op::Rmdir(p) => none(res(w.direct.rmdir(p).await, |()| Res::Unit)),
                Op::Cp(s, t, d) => none(res(w.fs(*d).cp_file(s, t).await, |()| Res::Unit)),
                Op::Mv(s, t, d) => none(res(w.fs(*d).mv_file(s, t).await, |()| Res::Unit)),
                Op::Touch(p, t, d) => none(res(w.fs(*d).touch(p, *t).await, |()| Res::Unit)),
                Op::Put(l, p, m) => none(res(
                    w.defaults.put_file(Path::new(l), p, &mode_opts(*m)).await,
                    |()| Res::Unit,
                )),
                Op::Get(p, l) => none(res(w.defaults.get_file(p, Path::new(l)).await, |()| {
                    Res::Unit
                })),
                Op::LocalSet(l, data) => none(res(
                    fsfast_core::localio::write(l, data)
                        .await
                        .map_err(Error::from),
                    |()| Res::Unit,
                )),
                Op::OpenRead(p, _) => match w.direct.open_read(p, &ReadOptions::default()).await {
                    Ok(h) => (Res::Unit, Some(NewH::Read(h))),
                    Err(e) => none(Res::Err(e)),
                },
                Op::ReadAt(_, off, len) => {
                    let h = read.expect("open handle");
                    none(res(h.read_at(*off, *len as usize).await, Res::Data))
                }
                Op::ReadRanges(_, rs) => {
                    let h = read.expect("open handle");
                    let rs: Vec<_> = rs.iter().map(|(s, e)| *s..*e).collect();
                    none(res(h.read_ranges(&rs).await, Res::DataVec))
                }
                Op::CloseRead(_) => {
                    let h = read.expect("open handle");
                    none(res(h.close().await, |()| Res::Unit))
                }
                Op::OpenWrite(p, m, _) => match w.direct.open_write(p, &mode_opts(*m)).await {
                    Ok(h) => (Res::Unit, Some(NewH::Write(h))),
                    Err(e) => none(Res::Err(e)),
                },
                Op::Write(..) | Op::Flush(_) | Op::Close(_) | Op::Abort(_) | Op::Drop(_) => {
                    match write.expect("open handle") {
                        Err(h) => {
                            drop(h);
                            none(Res::Unit)
                        }
                        Ok(i) => {
                            let h = &mut writes[i].1;
                            none(res(
                                match op {
                                    Op::Write(_, d) => h.write(Bytes::from(d.clone())).await,
                                    Op::Flush(_) => h.flush().await,
                                    Op::Close(_) => h.close().await,
                                    _ => h.abort().await,
                                },
                                |()| Res::Unit,
                            ))
                        }
                    }
                }
                Op::VCat(i, s, e) => {
                    let p = &w.vobjs[*i].0;
                    let r = ByteRange::Bounded { start: *s, end: *e };
                    none(res(w.defaults.cat_file(p, r).await, Res::Data))
                }
                Op::VRanges(i, rs) => {
                    let p = &w.vobjs[*i].0;
                    let rs: Vec<_> = rs.iter().map(|(s, e)| *s..*e).collect();
                    none(res(w.defaults.cat_ranges(p, &rs).await, Res::DataVec))
                }
            }
        }
    }

    /// Oracles after a cancelled operation.
    fn check_cancelled(
        &mut self,
        w: &World,
        id: u64,
        op: &Op,
        t0: u64,
        t1: u64,
        local_before: Option<Vec<u8>>,
    ) {
        match op {
            Op::Get(p, l) => {
                sometimes(&w.sim, "get-file:cancelled");
                let now = w.sim.localio().file(l);
                if now.is_some() && now != local_before {
                    let canon = strip(p);
                    let full = now
                        .as_deref()
                        .is_some_and(|d| w.versions.matches_full(&canon, t0, t1, d));
                    if !full {
                        w.violation(
                            "get-file-cancel-leaves-partial",
                            format!(
                                "op {id}: get_file({p:?}, {l:?}) was cancelled and left {} bytes in the local file (before: {:?} bytes), not a full copy of any version of the remote",
                                now.as_ref().map_or(0, Vec::len),
                                local_before.as_ref().map(Vec::len)
                            ),
                        );
                    }
                }
            }
            Op::Put(l, p, _) => {
                sometimes(&w.sim, "put-file:cancelled");
                self.check_no_partial(w, id, "put-cancel-publishes-partial", p, t0, t1, |_| {
                    local_before.clone().into_iter().collect()
                });
                let _ = l;
            }
            Op::Cp(s, t, true) | Op::Mv(s, t, true) => {
                let src = strip(s);
                self.check_no_partial(w, id, "copy-cancel-publishes-partial", t, t0, t1, |v| {
                    v.during(&src, t0, t1)
                        .into_iter()
                        .flatten()
                        .map(|b| b.to_vec())
                        .collect()
                });
            }
            _ => {}
        }
    }

    /// Nothing operation `id` published at `dst` may be a proper, non-empty
    /// prefix of a source content without being a full one.
    #[allow(clippy::too_many_arguments)]
    fn check_no_partial(
        &self,
        w: &World,
        id: u64,
        tag: &str,
        dst: &str,
        t0: u64,
        t1: u64,
        sources: impl Fn(&Versions) -> Vec<Vec<u8>>,
    ) {
        let canon = strip(dst);
        let srcs = sources(&w.versions);
        if srcs.is_empty() {
            return;
        }
        // What this operation published: its own commits, plus (when no
        // other writer exists in the seed) any new version of the target,
        // which also catches a publish on drop.
        let mut mine: Vec<Bytes> = w
            .ctx
            .closes()
            .into_iter()
            .filter(|c| c.op == Some(id) && strip(&c.path) == canon)
            .map(|c| Bytes::from(c.data))
            .collect();
        if w.swarm.clients == 1 && w.swarm.actor_ops == 0 {
            mine.extend(
                w.versions
                    .during(&canon, t0, t1)
                    .into_iter()
                    .skip(1)
                    .flatten(),
            );
        }
        for v in &mine {
            let partial = !v.is_empty()
                && srcs.iter().any(|s| v.len() < s.len() && s.starts_with(v))
                && !srcs.iter().any(|s| s[..] == v[..]);
            if partial {
                let flags = w.ctx.flags_of(id);
                let tag = if flags.contains("short-read") {
                    "short-read-accepted"
                } else if flags.contains("unpinned-short") {
                    "unpinned-short-read-accepted"
                } else {
                    tag
                };
                w.violation(
                    tag,
                    format!(
                        "op {id}: after cancellation {dst:?} held a truncated copy ({} bytes) of its source (source versions of {:?} bytes; flags {flags:?})",
                        v.len(),
                        srcs.iter().map(Vec::len).collect::<Vec<_>>()
                    ),
                );
                return;
            }
        }
    }

    /// Oracles after a completed operation.
    #[allow(clippy::too_many_arguments)]
    fn check(
        &mut self,
        w: &World,
        id: u64,
        op: &Op,
        out: &Res,
        t0: u64,
        t1: u64,
        local_before: Option<Vec<u8>>,
    ) {
        let flags = w.ctx.flags_of(id);
        let short_tag = |what: &str| -> (&'static str, String) {
            if flags.contains("short-read") {
                (
                    "short-read-accepted",
                    format!(
                        "{what} (a read_at returned fewer bytes than asked, not at EOF, and the caller reported success)"
                    ),
                )
            } else if flags.contains("unpinned-short") {
                (
                    "unpinned-short-read-accepted",
                    format!(
                        "{what} (the unpinned file shrank during the read; the caller did not check the length)"
                    ),
                )
            } else {
                ("read-integrity", what.to_owned())
            }
        };
        let fault_free = w.swarm.cfg.before == 0.0
            && w.swarm.cfg.after == 0.0
            && w.swarm.cfg.short_read == 0.0
            && w.swarm.actor_ops == 0;
        match (op, out) {
            (Op::Cat(p, r, _), Res::Data(d)) => {
                let canon = strip(p);
                if !w.read_ok(&canon, t0, t1, d, |n| r.resolve(n)) {
                    let (tag, m) = short_tag(&format!(
                        "op {id}: cat_file({p:?}, {r:?}) returned {} bytes that are not that range of any version during the call",
                        d.len()
                    ));
                    w.violation(tag, m);
                } else if fault_free && op.via_defaults() {
                    let read = w.ctx.cost().per_op.get(&id).map(|c| c.1).unwrap_or(0);
                    if read != d.len() as u64 {
                        w.violation(
                            "cost-exact-read",
                            format!(
                                "op {id}: cat_file returned {} bytes but read {read}",
                                d.len()
                            ),
                        );
                    }
                }
            }
            (Op::CatRanges(p, rs, _), Res::DataVec(ds)) => {
                let canon = strip(p);
                let vs = w.versions.during(&canon, t0, t1);
                let fits = |v: &Bytes, i: usize| {
                    let n = v.len() as u64;
                    let s = rs[i].0.min(n);
                    let e = rs[i].1.min(n).max(s);
                    v.get(s as usize..e as usize) == Some(&ds[i][..])
                };
                let ok = if w.pinned {
                    vs.iter()
                        .flatten()
                        .any(|v| (0..ds.len()).all(|i| fits(v, i)))
                } else {
                    // The handle's size at open (one version) clamps every
                    // range; each byte may come from any version (torn).
                    let all: Vec<&Bytes> = vs.iter().flatten().collect();
                    all.iter().any(|sz| {
                        let n = sz.len() as u64;
                        (0..ds.len()).all(|i| {
                            let st = rs[i].0.min(n);
                            let en = rs[i].1.min(n).max(st);
                            ds[i].len() as u64 == en - st
                                && ds[i].iter().enumerate().all(|(j, b)| {
                                    all.iter().any(|u| u.get(st as usize + j) == Some(b))
                                })
                        })
                    })
                };
                if ds.len() != rs.len() || !ok {
                    let (tag, m) = short_tag(&format!(
                        "op {id}: cat_ranges({p:?}, {rs:?}) returned pieces of {:?} bytes inconsistent with every version",
                        ds.iter().map(Bytes::len).collect::<Vec<_>>()
                    ));
                    w.violation(tag, m);
                }
            }
            (Op::Get(p, l), Res::Unit) => {
                let canon = strip(p);
                let got = w.sim.localio().file(l);
                let ok = got
                    .as_deref()
                    .is_some_and(|d| w.read_ok(&canon, t0, t1, d, |n| (0, n)));
                if !ok {
                    let (tag, m) = short_tag(&format!(
                        "op {id}: get_file({p:?}, {l:?}) returned Ok but the local file ({:?} bytes) is not a full copy of any version",
                        got.as_ref().map(Vec::len)
                    ));
                    w.violation(tag, m);
                } else if fault_free {
                    let c = w.ctx.cost().per_op.get(&id).copied().unwrap_or_default();
                    let n = got.as_ref().map_or(0, Vec::len) as u64;
                    if c.1 != n {
                        w.violation(
                            "cost-exact-read",
                            format!("op {id}: get_file wrote {n} bytes but read {}", c.1),
                        );
                    }
                    if c.2 > w.swarm.budget && n > w.swarm.budget {
                        w.violation(
                            "get-file-unbudgeted",
                            format!(
                                "op {id}: get_file had {} bytes of reads in flight outside any memory budget (world budget {} = 2 x request_size; get_file buffers up to request_size x max_concurrency and consults no MemoryBudget)",
                                c.2, w.swarm.budget
                            ),
                        );
                    }
                }
            }
            (Op::Get(p, l), Res::Err(e)) => {
                let now = w.sim.localio().file(l);
                if now.is_some() && now != local_before {
                    w.violation(
                        "get-file-error-leaves-partial",
                        format!(
                            "op {id}: get_file({p:?}, {l:?}) failed ({e}) and left {} bytes in the local file",
                            now.map_or(0, |v| v.len())
                        ),
                    );
                }
            }
            (Op::Put(l, p, _), Res::Unit) => {
                let rec = w.ctx.closes().into_iter().find(|c| c.op == Some(id));
                match (&local_before, rec) {
                    (None, _) => w.violation(
                        "put-file-integrity",
                        format!("op {id}: put_file({l:?}, {p:?}) returned Ok but the local file did not exist"),
                    ),
                    (Some(src), Some(rec)) if rec.data == *src => {}
                    (Some(src), rec) => w.violation(
                        "put-file-integrity",
                        format!(
                            "op {id}: put_file({l:?}, {p:?}) returned Ok but committed {:?} bytes of a {}-byte local file",
                            rec.map(|r| r.data.len()),
                            src.len()
                        ),
                    ),
                }
            }
            (Op::Put(_, p, _), Res::Err(_)) => {
                self.check_no_partial(w, id, "put-error-publishes-partial", p, t0, t1, |_| {
                    local_before.clone().into_iter().collect()
                });
            }
            (Op::Pipe(p, data, _, true), Res::Unit) => {
                let rec = w.ctx.closes().into_iter().find(|c| c.op == Some(id));
                if rec.as_ref().map(|r| &r.data) != Some(data) {
                    w.violation(
                        "pipe-file-integrity",
                        format!(
                            "op {id}: pipe_file({p:?}) returned Ok but committed {:?} of {} bytes",
                            rec.map(|r| r.data.len()),
                            data.len()
                        ),
                    );
                }
            }
            (Op::Cp(s, t, d) | Op::Mv(s, t, d), Res::Unit) => {
                let (src, dst) = (strip(s), strip(t));
                if src == dst {
                    return;
                }
                if self.src_was_dir
                    || is_dir(&w.mem, &src)
                    || is_dir(&w.mem, &dst)
                    || w.versions.during(&src, t0, t1).iter().all(Option::is_none)
                {
                    return; // the source was a directory (or never a file)
                }
                let committed: Vec<Vec<u8>> = if *d {
                    w.ctx
                        .closes()
                        .into_iter()
                        .filter(|c| c.op == Some(id))
                        .map(|c| c.data)
                        .collect()
                } else {
                    // Every version of the target during the call (an
                    // unchanged target already held the source's bytes).
                    w.versions
                        .during(&dst, t0, t1)
                        .into_iter()
                        .flatten()
                        .map(|b| b.to_vec())
                        .collect()
                };
                let ok = committed
                    .iter()
                    .any(|c| w.read_ok(&src, t0, t1, c, |n| (0, n)));
                if !ok {
                    let (tag, m) = short_tag(&format!(
                        "op {id}: {}({s:?}, {t:?}) returned Ok but committed {:?} bytes, not any version of the source",
                        op.kind(),
                        committed.iter().map(Vec::len).collect::<Vec<_>>()
                    ));
                    w.violation(tag, m);
                }
            }
            (Op::Mv(s, t, true), Res::Err(_)) => {
                let (src, dst) = (strip(s), strip(t));
                let copied = w
                    .ctx
                    .closes()
                    .iter()
                    .any(|c| c.op == Some(id) && strip(&c.path) == dst);
                if copied && w.versions.current(&src).is_some() && src != dst {
                    sometimes(&w.sim, "mv:copied-not-removed");
                }
            }
            (Op::Makedirs(p, true, d), Res::Err(e))
                if e.kind() == fsfast_core::ErrorKind::AlreadyExists =>
            {
                let canon = strip(p);
                let is_dir = w
                    .mem
                    .info(&canon)
                    .now_or_never()
                    .and_then(|r| r.ok())
                    .is_some_and(|i| i.is_dir());
                // Attributed to the known check-then-act race only when the
                // race window was really entered: the default reached
                // `mkdir` (its `info` saw no directory), or the path was a
                // file at some point during the call (`info` saw a file that
                // a concurrent actor then replaced by a directory). An
                // `AlreadyExists` for a directory that `info` found is a
                // different bug and fails the base world too.
                let raced = w.ctx.flags_of(id).contains("mkdir-called")
                    || w.versions
                        .during(&canon, t0, t1)
                        .into_iter()
                        .any(|v| v.is_some());
                if is_dir {
                    let tag = match (*d, raced) {
                        (true, true) => "makedirs-race",
                        (true, false) => "makedirs-exist-ok",
                        (false, _) => "makedirs-direct",
                    };
                    w.violation(
                        tag,
                        format!("op {id}: makedirs({p:?}, exist_ok=True) failed with AlreadyExists although {canon:?} is a directory (a concurrent mkdir won the race between info and mkdir)"),
                    );
                }
            }
            (Op::Touch(p, false, true), Res::Unit) => {
                let canon = strip(p);
                if let Some(rec) = w.ctx.closes().into_iter().find(|c| c.op == Some(id)) {
                    let before = w
                        .versions
                        .during(&canon, rec.opened_at, rec.opened_at)
                        .into_iter()
                        .next()
                        .flatten();
                    if let Some(b) = before
                        && !b.is_empty()
                    {
                        w.violation(
                            "touch-truncates-existing",
                            format!("op {id}: touch({p:?}, truncate=False) returned Ok and replaced an existing {}-byte file with an empty one (created between its exists() check and its write)", b.len()),
                        );
                    }
                }
            }
            (Op::Find(p, _, _, true), Res::Infos(v)) => {
                if v.windows(2).any(|x| x[0].name > x[1].name) {
                    w.violation("find-unsorted", format!("op {id}: find({p:?}) not sorted"));
                }
                for i in v.iter().filter(|i| !i.is_dir()) {
                    let ok = w
                        .versions
                        .during(&i.name, t0, t1)
                        .iter()
                        .flatten()
                        .any(|b| b.len() as u64 == i.size);
                    if !ok {
                        w.violation(
                            "find-phantom",
                            format!("op {id}: find({p:?}) listed {:?} ({} bytes), which no version had during the call", i.name, i.size),
                        );
                    }
                }
            }
            (Op::ReadAt(h, off, len), Res::Data(d)) => {
                if flags.contains("short-read") {
                    return; // the injected violation itself, seen by the driver
                }
                let Some(rh) = self.reads.iter().find(|r| r.id == *h) else {
                    return;
                };
                let ok = rh
                    .versions(w, t1)
                    .iter()
                    .any(|v| rh.fits(v, *off, off.saturating_add(*len), d));
                if !ok {
                    w.violation(
                        "read-integrity",
                        format!("op {id}: read_at({off}, {len}) on handle {h} ({:?}) returned {} bytes matching no version", rh.path, d.len()),
                    );
                }
            }
            (Op::ReadRanges(h, rs), Res::DataVec(ds)) => {
                let Some(rh) = self.reads.iter().find(|r| r.id == *h) else {
                    return;
                };
                let vs = rh.versions(w, t1);
                let fits = |v: &Bytes, i: usize| rh.fits(v, rs[i].0, rs[i].1, &ds[i]);
                let ok = ds.len() == rs.len()
                    && if w.pinned {
                        vs.iter().any(|v| (0..ds.len()).all(|i| fits(v, i)))
                    } else {
                        (0..ds.len()).all(|i| vs.iter().any(|v| fits(v, i)))
                    };
                if !ok {
                    let (tag, m) = short_tag(&format!(
                        "op {id}: read_ranges({rs:?}) on handle {h} ({:?}) returned pieces of {:?} bytes matching no version",
                        rh.path,
                        ds.iter().map(Bytes::len).collect::<Vec<_>>()
                    ));
                    w.violation(tag, m);
                }
            }
            (Op::VCat(i, s, e), Res::Data(d)) => {
                sometimes(&w.sim, "vobj:read");
                let o = w.vobjs[*i].1;
                let r = ByteRange::Bounded { start: *s, end: *e }.resolve(o.size);
                if d.len() as u64 != r.end - r.start || o.check(r.start, d).is_some() {
                    let (tag, m) = short_tag(&format!(
                        "op {id}: cat_file of virtual object ({} bytes) range {s}..{e} returned {} bytes, first bad offset {:?}",
                        o.size,
                        d.len(),
                        o.check(r.start, d)
                    ));
                    w.violation(
                        if tag == "read-integrity" {
                            "vobj-integrity"
                        } else {
                            tag
                        },
                        m,
                    );
                }
            }
            (Op::VRanges(i, rs), Res::DataVec(ds)) => {
                sometimes(&w.sim, "vobj:read");
                let o = w.vobjs[*i].1;
                for (k, (s, e)) in rs.iter().enumerate() {
                    let st = (*s).min(o.size);
                    let en = (*e).min(o.size).max(st);
                    let d = ds.get(k).cloned().unwrap_or_default();
                    if d.len() as u64 != en - st || o.check(st, &d).is_some() {
                        let (tag, m) = short_tag(&format!(
                            "op {id}: cat_ranges of virtual object ({} bytes) range {s}..{e} returned {} bytes",
                            o.size,
                            d.len()
                        ));
                        w.violation(
                            if tag == "read-integrity" {
                                "vobj-integrity"
                            } else {
                                tag
                            },
                            m,
                        );
                        break;
                    }
                }
            }
            _ => {}
        }
    }
}

/// Whether `p` is a directory of `mem` right now.
fn is_dir(mem: &MemoryFileSystem, p: &str) -> bool {
    mem.info(&strip(p))
        .now_or_never()
        .and_then(|r| r.ok())
        .is_some_and(|i| i.is_dir())
}

enum NewH {
    Read(Arc<dyn ReadHandle>),
    Write(Box<dyn WriteHandle>),
}

fn summary(r: &Res) -> String {
    match r {
        Res::Unit => "Ok".into(),
        Res::Bool(b) => format!("Ok({b})"),
        Res::Data(d) => format!("Ok({} bytes, {:016x})", d.len(), crate::rng::fnv1a(0, d)),
        Res::DataVec(v) => format!("Ok({:?})", v.iter().map(|d| d.len()).collect::<Vec<_>>()),
        Res::Infos(v) => format!(
            "Ok({:?})",
            v.iter()
                .map(|i| (i.name.as_str(), i.is_dir(), i.size))
                .collect::<Vec<_>>()
        ),
        Res::Multi(v) => format!(
            "{:?}",
            v.iter()
                .map(|r| r.as_ref().map_err(|e| e.kind()))
                .collect::<Vec<_>>()
        ),
        Res::Err(e) => format!("Err({:?})", e.kind()),
    }
}

#[allow(dead_code)]
fn _lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}
