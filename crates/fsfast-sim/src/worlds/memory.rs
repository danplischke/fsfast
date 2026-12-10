//! The first world: `fsfast-memory` driven by a seeded workload of
//! FileSystem operations (concurrent clients, read and write handles,
//! concurrent `read_at` on one handle, core's default `put_file` and
//! `get_file` over the simulated local disk), checked against [`ModelFs`]
//! by the linearizability checker, optionally behind the [`SimFs`] fault
//! wrapper (docs/DST_PLAN.md sections 4.4, 4.5, 12 Phase 0).
//!
//! Swarm testing: each seed draws its own number of clients and operations,
//! operation mix (a random subset of kinds is switched off), perturbation
//! and cancellation intensity, and fault rates, including "none at all".
//!
//! Exclusions, all documented in docs/dst/simulator.md: `FileInfo.version`
//! (memory's generation counter is process-global, a known Phase 1 item)
//! and timestamps (memory reads `SystemTime::now()` directly) are not
//! compared with the model; timestamps enter the trace hash only when the
//! interposer makes them deterministic.

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use bytes::Bytes;
use fsfast_core::{
    ByteRange, FileInfo, FileSystem, FindOptions, ReadHandle, ReadOptions, WriteHandle, WriteMode,
    WriteOptions,
};
use fsfast_memory::MemoryFileSystem;

use crate::history::{self, History, Observed};
use crate::model::{Call, Entry, Mode, ModelFs, Outcome, Profile, RangeSpec, Snapshot};
use crate::rng::SimRng;
use crate::sched::{OpContext, PerturbConfig};
use crate::simfs::{FaultConfig, SimFs};
use crate::trace::Tag;
use crate::world::{Body, Sim, WorldSpec};

/// The world registration.
pub const WORLD: WorldSpec = WorldSpec {
    name: "memory",
    about: "fsfast-memory under ModelFs: concurrent clients, handles, put/get over localio, SimFs faults",
    body,
};

fn body(sim: Sim) -> Body {
    Box::pin(run(sim))
}

const ALPHABET: [&str; 3] = ["a", "b", "c"];
const MAX_DEPTH: usize = 3;

/// Every path of the key space, canonical form (root first).
fn universe() -> Vec<String> {
    let mut out = vec![String::new()];
    let mut level = vec![String::new()];
    for _ in 0..MAX_DEPTH {
        let mut next = Vec::new();
        for p in &level {
            for c in ALPHABET {
                next.push(format!("{p}/{c}"));
            }
        }
        out.extend(next.iter().cloned());
        level = next;
    }
    out
}

/// Operation kinds the generator chooses from.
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
    OpenRead,
    ReadAt,
    ReadMany,
    CloseRead,
    OpenWrite,
    Write,
    Flush,
    Close,
    Abort,
    DropWrite,
    Put,
    Get,
    LocalSet,
}

const KINDS: [Kind; 28] = [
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
    Kind::OpenRead,
    Kind::ReadAt,
    Kind::ReadMany,
    Kind::CloseRead,
    Kind::OpenWrite,
    Kind::Write,
    Kind::Flush,
    Kind::Close,
    Kind::Abort,
    Kind::DropWrite,
    Kind::Put,
    Kind::Get,
    Kind::LocalSet,
];

/// One seed's configuration (swarm testing, docs/DST_PLAN.md section 4.8).
#[derive(Debug, Clone)]
struct Swarm {
    clients: usize,
    ops: usize,
    weights: Vec<u32>,
    perturb: PerturbConfig,
    cancel_prob: f64,
    faults: FaultConfig,
    data_max: u64,
    path_variants: bool,
}

impl Swarm {
    fn draw(sim: &Sim) -> Swarm {
        let r = &sim.streams().swarm;
        let cfg = sim.cfg();
        let clients = (r.range(1, 4) as usize).min(cfg.max_clients.unwrap_or(usize::MAX));
        let ops = (r.range(4, 60) as usize).min(cfg.max_ops.unwrap_or(usize::MAX));
        let mut weights: Vec<u32> = KINDS
            .iter()
            .map(|_| {
                if r.chance(0.8) {
                    r.range(1, 10) as u32
                } else {
                    0
                }
            })
            .collect();
        // Keep something that writes.
        weights[6] = weights[6].max(1);
        let perturb = PerturbConfig {
            delay_prob: *r.pick(&[0.0, 0.1, 0.3, 0.6]),
            max_delays: r.range(1, 4) as u32,
            panic_at: None,
            max_blocking_yields: r.range(0, 3) as u32,
        };
        let cancel_prob = *r.pick(&[0.0, 0.0, 0.05, 0.2]);
        let faults = if r.chance(0.5) {
            FaultConfig::NONE
        } else {
            FaultConfig {
                before: *r.pick(&[0.02, 0.1, 0.25]),
                after: *r.pick(&[0.0, 0.02, 0.1]),
            }
        };
        let faults = if cfg.no_faults {
            FaultConfig::NONE
        } else {
            faults
        };
        Swarm {
            clients,
            ops,
            weights,
            perturb,
            cancel_prob,
            faults,
            data_max: *r.pick(&[0, 8, 48]),
            path_variants: r.chance(0.5),
        }
    }
}

type Fs = SimFs<MemoryFileSystem>;

struct Ctx {
    sim: Sim,
    fs: Fs,
    history: Arc<Mutex<History>>,
    universe: Vec<String>,
    swarm: Swarm,
}

impl Ctx {
    fn history(&self) -> MutexGuard<'_, History> {
        self.history.lock().unwrap_or_else(|e| e.into_inner())
    }
}

async fn run(sim: Sim) {
    let swarm = Swarm::draw(&sim);
    sim.set_perturb(swarm.perturb);
    sim.trace()
        .record_fmt(Tag::Note, format_args!("swarm {swarm:?}"));
    let history = Arc::new(Mutex::new(History::new()));
    let fs = SimFs::new(
        MemoryFileSystem::new_isolated(),
        sim.clone(),
        swarm.faults,
        history.clone(),
    );
    for c in 0..swarm.clients {
        if let Err(e) = fsfast_core::localio::create_dir_all(format!("/local/c{c}")).await {
            sim.fail(format!("setting up the local disk: {e}"));
        }
    }
    let ctx = Arc::new(Ctx {
        sim: sim.clone(),
        fs,
        history: history.clone(),
        universe: universe(),
        swarm: swarm.clone(),
    });
    // Client streams are forked up front, in client order, so each client's
    // operations do not depend on how the others interleave.
    let mut tasks = Vec::new();
    for c in 0..swarm.clients {
        let work = sim.streams().workload.fork();
        let data = sim.streams().data.fork();
        let ctx = ctx.clone();
        tasks.push(fsfast_core::task::spawn(async move {
            Client::new(c, work, data).run(&ctx).await;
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
    // Observe the final state, with no faults and no concurrency.
    let universe = ctx.universe.clone();
    let mut snap = Client::new(usize::MAX, SimRng::new(0), SimRng::new(0));
    snap.call(&ctx, Call::Snapshot { universe }, None).await;

    let h = history.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let n = h.ops().len();
    match history::check(&h, &ModelFs::new(Profile::MEMORY)) {
        Ok(()) => sim
            .trace()
            .record_fmt(Tag::Note, format_args!("linearizable ({n} operations)")),
        Err(v) => sim.fail(format!("model equivalence (ModelFs):\n{}", v.report)),
    }
}

fn mode_of(m: Mode) -> WriteOptions {
    WriteOptions::default().with_mode(match m {
        Mode::Overwrite => WriteMode::Overwrite,
        Mode::CreateNew => WriteMode::CreateNew,
        Mode::Append => WriteMode::Append,
    })
}

fn entry(i: &FileInfo) -> Entry {
    Entry {
        name: i.name.clone(),
        dir: i.is_dir(),
        size: if i.is_dir() { 0 } else { i.size },
    }
}

fn byte_range(r: RangeSpec) -> ByteRange {
    match r {
        RangeSpec::Full => ByteRange::Full,
        RangeSpec::Bounded(start, end) => ByteRange::Bounded { start, end },
        RangeSpec::From(s) => ByteRange::From(s),
        RangeSpec::Suffix(n) => ByteRange::Suffix(n),
    }
}

/// Timestamps go into the trace only when the interposer makes the raw
/// clock memory reads deterministic.
fn note_times(sim: &Sim, infos: &[FileInfo]) {
    if !sim.raw_clock_deterministic() {
        return;
    }
    let t: Vec<u128> = infos
        .iter()
        .filter_map(|i| i.modified)
        .filter_map(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .collect();
    sim.trace()
        .record_fmt(Tag::Note, format_args!("mtimes {t:?}"));
}

fn err(e: fsfast_core::Error) -> Outcome {
    Outcome::Err(e.kind())
}

/// A handle produced by an operation.
enum NewHandle {
    Read(Arc<dyn ReadHandle>),
    Write(Box<dyn WriteHandle>),
}

struct Client {
    idx: usize,
    work: SimRng,
    data: SimRng,
    reads: Vec<(u64, Arc<dyn ReadHandle>)>,
    writes: Vec<(u64, Box<dyn WriteHandle>)>,
}

impl Client {
    fn new(idx: usize, work: SimRng, data: SimRng) -> Self {
        Client {
            idx,
            work,
            data,
            reads: Vec::new(),
            writes: Vec::new(),
        }
    }

    fn path(&self, ctx: &Ctx) -> String {
        let p = self.work.pick(&ctx.universe).clone();
        if !ctx.swarm.path_variants {
            return p;
        }
        match self.work.below(6) {
            0 => p.trim_start_matches('/').to_owned(),
            1 => format!("{p}/"),
            2 => format!("memory://{}", p.trim_start_matches('/')),
            _ => p,
        }
    }

    fn local(&self) -> String {
        format!("/local/c{}/f{}", self.idx, self.work.below(3))
    }

    fn bytes(&self, ctx: &Ctx) -> Vec<u8> {
        let n = self.work.range(0, ctx.swarm.data_max);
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

    fn range(&self) -> RangeSpec {
        let n = || self.work.range(0, 70);
        match self.work.below(4) {
            0 => RangeSpec::Full,
            1 => RangeSpec::Bounded(n(), n()),
            2 => RangeSpec::From(n()),
            _ => RangeSpec::Suffix(n()),
        }
    }

    fn pick_read(&self) -> u64 {
        self.reads[self.work.below(self.reads.len() as u64) as usize].0
    }

    fn pick_write(&self) -> u64 {
        self.writes[self.work.below(self.writes.len() as u64) as usize].0
    }

    /// Generate the next call.
    fn next_call(&self, ctx: &Ctx, sim: &Sim) -> Call {
        let mut kind = KINDS[self.work.weighted(&ctx.swarm.weights)];
        if matches!(kind, Kind::ReadAt | Kind::ReadMany | Kind::CloseRead) && self.reads.is_empty()
        {
            kind = Kind::OpenRead;
        }
        if matches!(
            kind,
            Kind::Write | Kind::Flush | Kind::Close | Kind::Abort | Kind::DropWrite
        ) && self.writes.is_empty()
        {
            kind = Kind::OpenWrite;
        }
        match kind {
            Kind::Info => Call::Info(self.path(ctx)),
            Kind::Exists => Call::Exists(self.path(ctx)),
            Kind::Ls => Call::Ls(self.path(ctx)),
            Kind::Find => Call::Find {
                path: self.path(ctx),
                maxdepth: *self.work.pick(&[None, None, Some(1), Some(2)]),
                withdirs: self.work.chance(0.5),
            },
            Kind::Cat => Call::Cat {
                path: self.path(ctx),
                range: self.range(),
            },
            Kind::CatRanges => Call::CatRanges {
                path: self.path(ctx),
                ranges: (0..self.work.range(1, 3))
                    .map(|_| (self.work.range(0, 70), self.work.range(0, 70)))
                    .collect(),
            },
            Kind::Pipe => Call::Pipe {
                path: self.path(ctx),
                data: self.bytes(ctx),
                mode: self.mode(),
            },
            Kind::Rm => Call::Rm(self.path(ctx)),
            Kind::RmMany => {
                Call::RmMany((0..self.work.range(1, 3)).map(|_| self.path(ctx)).collect())
            }
            Kind::Mkdir => Call::Mkdir {
                path: self.path(ctx),
                parents: self.work.chance(0.5),
            },
            Kind::Makedirs => Call::Makedirs {
                path: self.path(ctx),
                exist_ok: self.work.chance(0.5),
            },
            Kind::Rmdir => Call::Rmdir(self.path(ctx)),
            Kind::Cp => Call::Cp {
                src: self.path(ctx),
                dst: self.path(ctx),
            },
            Kind::Mv => Call::Mv {
                src: self.path(ctx),
                dst: self.path(ctx),
            },
            Kind::Touch => Call::Touch {
                path: self.path(ctx),
                truncate: self.work.chance(0.5),
            },
            Kind::OpenRead => Call::OpenRead {
                path: self.path(ctx),
                h: sim.next_id(),
            },
            Kind::ReadAt => Call::ReadAt {
                h: self.pick_read(),
                off: self.work.range(0, 70),
                len: self.work.range(0, 40),
            },
            Kind::ReadMany => Call::ReadMany {
                h: self.pick_read(),
                ranges: (0..self.work.range(2, 4))
                    .map(|_| (self.work.range(0, 70), self.work.range(0, 40)))
                    .collect(),
            },
            Kind::CloseRead => Call::CloseRead {
                h: self.pick_read(),
            },
            Kind::OpenWrite => Call::OpenWrite {
                path: self.path(ctx),
                mode: self.mode(),
                h: sim.next_id(),
            },
            Kind::Write => Call::Write {
                h: self.pick_write(),
                data: self.bytes(ctx),
            },
            Kind::Flush => Call::Flush {
                h: self.pick_write(),
            },
            Kind::Close => Call::Close {
                h: self.pick_write(),
            },
            Kind::Abort => Call::Abort {
                h: self.pick_write(),
            },
            Kind::DropWrite => Call::Drop {
                h: self.pick_write(),
            },
            Kind::Put => Call::Put {
                local: self.local(),
                remote: self.path(ctx),
                mode: self.mode(),
            },
            Kind::Get => Call::Get {
                remote: self.path(ctx),
                local: self.local(),
            },
            Kind::LocalSet => Call::LocalSet {
                local: self.local(),
                data: self.bytes(ctx),
            },
        }
    }

    async fn run(mut self, ctx: &Ctx) {
        let sim = ctx.sim.clone();
        for _ in 0..ctx.swarm.ops {
            let call = self.next_call(ctx, &sim);
            // Dropping a handle is not cancellable (the drop is the effect).
            let cancel = !matches!(call, Call::Drop { .. })
                && sim.streams().schedule.chance(ctx.swarm.cancel_prob);
            let cancel_at = cancel.then(|| sim.streams().schedule.range(0, 3));
            self.call(ctx, call, cancel_at).await;
        }
        // Release everything: drop write handles, close read handles.
        while let Some((h, _)) = self.writes.last() {
            let h = *h;
            self.call(ctx, Call::Drop { h }, None).await;
        }
        while let Some((h, _)) = self.reads.last() {
            let h = *h;
            self.call(ctx, Call::CloseRead { h }, None).await;
        }
    }

    /// Run one operation through the op wrapper and record it.
    async fn call(&mut self, ctx: &Ctx, call: Call, cancel_at: Option<u64>) {
        let sim = &ctx.sim;
        let id = sim.next_id();
        let client = self.idx;
        ctx.history().invoke(id, client, call.clone());
        sim.trace()
            .record_fmt(Tag::OpStart, format_args!("c{client} op {id} {call:?}"));
        sim.stats_mut().ops += 1;
        let single = !matches!(
            call,
            Call::Put { .. } | Call::Get { .. } | Call::Snapshot { .. } | Call::LocalSet { .. }
        );
        let op_ctx = OpContext {
            id,
            after_effect_ok: single,
            faults_ok: !matches!(call, Call::Snapshot { .. }),
        };
        let res = {
            let fut = self.exec(ctx, &call);
            sim.op(op_ctx, cancel_at, fut).await
        };
        let kind = call.kind();
        {
            let mut st = sim.stats_mut();
            let e = st.per_kind.entry(kind.to_owned()).or_default();
            e.0 = e.0.max(res.inner_polls);
            if res.value.is_none() {
                e.1.push(res.polls);
                st.cancelled += 1;
            }
        }
        match res.value {
            Some((outcome, new)) => {
                match new {
                    Some(NewHandle::Read(r)) => {
                        if let Call::OpenRead { h, .. } = call {
                            self.reads.push((h, r));
                        }
                    }
                    Some(NewHandle::Write(w)) => {
                        if let Call::OpenWrite { h, .. } = call {
                            self.writes.push((h, w));
                        }
                    }
                    None => {}
                }
                match &call {
                    Call::Drop { h } => self.writes.retain(|(x, _)| x != h),
                    Call::CloseRead { h } => self.reads.retain(|(x, _)| x != h),
                    _ => {}
                }
                sim.trace()
                    .record_fmt(Tag::OpEnd, format_args!("op {id} -> {outcome:?}"));
                ctx.history().complete(id, Observed::Done(outcome));
            }
            None => {
                sim.trace()
                    .record_fmt(Tag::OpEnd, format_args!("op {id} cancelled"));
                ctx.history().complete(id, Observed::Cancelled);
            }
        }
    }

    /// The future that performs `call` against the filesystem.
    fn exec<'a>(
        &'a mut self,
        ctx: &'a Ctx,
        call: &'a Call,
    ) -> impl std::future::Future<Output = (Outcome, Option<NewHandle>)> + Send + 'a {
        let fs = &ctx.fs;
        let sim = &ctx.sim;
        let read = |h: &u64| {
            self.reads
                .iter()
                .find(|(x, _)| x == h)
                .map(|(_, r)| r.clone())
        };
        let read_handle = match call {
            Call::ReadAt { h, .. } | Call::ReadMany { h, .. } | Call::CloseRead { h } => read(h),
            _ => None,
        };
        let write_handle = match call {
            Call::Write { h, .. }
            | Call::Flush { h }
            | Call::Close { h }
            | Call::Abort { h }
            | Call::Drop { h } => {
                let i = self.writes.iter().position(|(x, _)| x == h);
                i.map(|i| {
                    if matches!(call, Call::Drop { .. }) {
                        // Moved out: dropped inside the operation.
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
            let none = |o: Outcome| (o, None);
            match call {
                Call::Info(p) => match fs.info(p).await {
                    Ok(i) => {
                        note_times(sim, std::slice::from_ref(&i));
                        none(Outcome::Info(entry(&i)))
                    }
                    Err(e) => none(err(e)),
                },
                Call::Exists(p) => none(match fs.exists(p).await {
                    Ok(b) => Outcome::Bool(b),
                    Err(e) => err(e),
                }),
                Call::Ls(p) => none(match fs.ls(p).await {
                    Ok(v) => {
                        note_times(sim, &v);
                        Outcome::List(v.iter().map(entry).collect())
                    }
                    Err(e) => err(e),
                }),
                Call::Find {
                    path,
                    maxdepth,
                    withdirs,
                } => {
                    let opts = FindOptions {
                        maxdepth: *maxdepth,
                        withdirs: *withdirs,
                    };
                    none(match fs.find(path, &opts).await {
                        Ok(v) => {
                            note_times(sim, &v);
                            Outcome::List(v.iter().map(entry).collect())
                        }
                        Err(e) => err(e),
                    })
                }
                Call::Cat { path, range } => {
                    none(match fs.cat_file(path, byte_range(*range)).await {
                        Ok(b) => Outcome::Data(b.to_vec()),
                        Err(e) => err(e),
                    })
                }
                Call::CatRanges { path, ranges } => {
                    let rs: Vec<std::ops::Range<u64>> =
                        ranges.iter().map(|(s, e)| *s..*e).collect();
                    none(match fs.cat_ranges(path, &rs).await {
                        Ok(v) => Outcome::DataVec(v.iter().map(|b| b.to_vec()).collect()),
                        Err(e) => err(e),
                    })
                }
                Call::Pipe { path, data, mode } => none(
                    match fs
                        .pipe_file(path, Bytes::from(data.clone()), &mode_of(*mode))
                        .await
                    {
                        Ok(()) => Outcome::Unit,
                        Err(e) => err(e),
                    },
                ),
                Call::Rm(p) => none(unit(fs.rm_file(p).await)),
                Call::RmMany(ps) => {
                    let r = fs.rm_files(ps).await;
                    none(Outcome::Multi(
                        r.into_iter().map(|r| r.map_err(|e| e.kind())).collect(),
                    ))
                }
                Call::Mkdir { path, parents } => none(unit(fs.mkdir(path, *parents).await)),
                Call::Makedirs { path, exist_ok } => none(unit(fs.makedirs(path, *exist_ok).await)),
                Call::Rmdir(p) => none(unit(fs.rmdir(p).await)),
                Call::Cp { src, dst } => none(unit(fs.cp_file(src, dst).await)),
                Call::Mv { src, dst } => none(unit(fs.mv_file(src, dst).await)),
                Call::Touch { path, truncate } => none(unit(fs.touch(path, *truncate).await)),
                Call::OpenRead { path, .. } => {
                    match fs.open_read(path, &ReadOptions::default()).await {
                        Ok(h) => (Outcome::Opened(h.size()), Some(NewHandle::Read(h))),
                        Err(e) => none(err(e)),
                    }
                }
                Call::ReadAt { off, len, .. } => {
                    let h = read_handle.expect("generated for an open handle");
                    none(match h.read_at(*off, *len as usize).await {
                        Ok(b) => Outcome::Data(b.to_vec()),
                        Err(e) => err(e),
                    })
                }
                Call::ReadMany { ranges, .. } => {
                    let h = read_handle.expect("generated for an open handle");
                    // Concurrent read_at calls on one handle.
                    let futs = ranges.iter().map(|(o, l)| h.read_at(*o, *l as usize));
                    let rs = futures::future::join_all(futs).await;
                    let mut out = Vec::new();
                    for r in rs {
                        match r {
                            Ok(b) => out.push(b.to_vec()),
                            Err(e) => return none(err(e)),
                        }
                    }
                    none(Outcome::DataVec(out))
                }
                Call::CloseRead { .. } => {
                    let h = read_handle.expect("generated for an open handle");
                    none(unit(h.close().await))
                }
                Call::OpenWrite { path, mode, .. } => {
                    match fs.open_write(path, &mode_of(*mode)).await {
                        Ok(w) => (Outcome::Unit, Some(NewHandle::Write(w))),
                        Err(e) => none(err(e)),
                    }
                }
                Call::Write { .. }
                | Call::Flush { .. }
                | Call::Close { .. }
                | Call::Abort { .. }
                | Call::Drop { .. } => {
                    let w = write_handle.expect("generated for an open handle");
                    match w {
                        Err(handle) => {
                            drop(handle);
                            none(Outcome::Unit)
                        }
                        Ok(i) => {
                            let w = &mut writes[i].1;
                            none(unit(match call {
                                Call::Write { data, .. } => {
                                    w.write(Bytes::from(data.clone())).await
                                }
                                Call::Flush { .. } => w.flush().await,
                                Call::Close { .. } => w.close().await,
                                _ => w.abort().await,
                            }))
                        }
                    }
                }
                Call::Put {
                    local,
                    remote,
                    mode,
                } => none(unit(
                    fs.put_file(Path::new(local), remote, &mode_of(*mode)).await,
                )),
                Call::Get { remote, local } => {
                    none(unit(fs.get_file(remote, Path::new(local)).await))
                }
                Call::LocalSet { local, data } => {
                    none(match fsfast_core::localio::write(local, data).await {
                        Ok(()) => Outcome::Unit,
                        Err(e) => err(e.into()),
                    })
                }
                Call::Snapshot { universe } => none(snapshot(sim, fs, universe).await),
            }
        }
    }
}

fn unit(r: fsfast_core::Result<()>) -> Outcome {
    match r {
        Ok(()) => Outcome::Unit,
        Err(e) => err(e),
    }
}

async fn snapshot(sim: &Sim, fs: &Fs, universe: &[String]) -> Outcome {
    let mut paths = Vec::new();
    for p in universe {
        let info = match fs.info(p).await {
            Ok(i) => Outcome::Info(entry(&i)),
            Err(e) => err(e),
        };
        let cat = match fs.cat_file(p, ByteRange::Full).await {
            Ok(b) => Outcome::Data(b.to_vec()),
            Err(e) => err(e),
        };
        paths.push((crate::model::strip(p), info, cat));
    }
    let all = FindOptions {
        maxdepth: None,
        withdirs: true,
    };
    let find = match fs.find("", &all).await {
        Ok(v) => Outcome::List(v.iter().map(entry).collect()),
        Err(e) => err(e),
    };
    let disk = sim.localio();
    let local = disk
        .paths()
        .into_iter()
        .filter(|p| !p.ends_with('/'))
        .filter_map(|p| disk.file(&p).map(|d| (p, d)))
        .collect();
    Outcome::Snapshot(Box::new(Snapshot { paths, find, local }))
}
