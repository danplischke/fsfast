//! The engine world (docs/DST_PLAN.md section 8.1, Phase 1): the shared
//! performance machinery of `fsfast-engine` over fault-injecting handles
//! and sinks, all sharing one small [`MemoryBudget`].
//!
//! * [`FileReader`]s in every cache mode read virtual objects (sizes up to
//!   and across 2^31 and 2^32, [`crate::vobj`]) through [`SimReadHandle`]s
//!   with faults also on background readahead fetches, under seeded
//!   cancellation. Every successful read must be the generator's bytes at
//!   the reader's position and exactly as long as asked (up to EOF).
//! * A heal phase turns faults off: every reader must then read correctly
//!   (no stale cached error, no poisoned state left by a fault or a
//!   cancelled read) and close.
//! * Close after failure: when a reader's `close()` failed or was
//!   cancelled, a second `close()` must close the handle (candidate 1).
//! * A [`PartUploader`] writes through a [`SimPartSink`]: a successful
//!   `finish` must describe exactly the bytes written, in order;
//!   `bytes_written` must count only accepted writes (candidate 8).
//! * Budget pressure: tasks that over-commit with `force_acquire` run
//!   beside a task waiting in `acquire`; the waiter must be served while
//!   there is room for it (candidate 6).
//! * At quiescence the budget is whole again (`in_use == 0`) and no read
//!   handle is left open.
//!
//! Known findings are counted as `finding:<tag>` in `engine` and fail in
//! `engine-strict` (replay lines), as in the core world.

use std::collections::BTreeMap;
use std::io::SeekFrom;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use fsfast_core::{ErrorKind, IoHints, ReadHandle, Result};
use fsfast_engine::{
    BlockCacheConfig, CacheMode, FileReader, MemoryBudget, PartSink, PartUploader, ReaderConfig,
    UploadConfig, UploadResult,
};
use futures::FutureExt;

use crate::cover::{self, Cover, FAULT_CLASSES, sometimes};
use crate::handles::{SimConfig, SimCtx, SimPartSink};
use crate::rng::SimRng;
use crate::sched::{OpContext, PerturbConfig};
use crate::trace::Tag;
use crate::vobj::{BOUNDARY_SIZES, VObj, VirtualHandle};
use crate::world::{Body, Sim, WorldSpec};

/// The world registration (known findings counted, not failed).
pub const WORLD: WorldSpec = WorldSpec {
    name: "engine",
    about: "FileReader (all cache modes), PartUploader and MemoryBudget over fault-injecting handles and sinks; heal phase",
    body,
};

/// The same world, failing on known findings.
pub const WORLD_STRICT: WorldSpec = WorldSpec {
    name: "engine-strict",
    about: "the engine world, failing on known findings too",
    body: body_strict,
};

fn body(sim: Sim) -> Body {
    Box::pin(run(sim, false))
}

fn body_strict(sim: Sim) -> Body {
    Box::pin(run(sim, true))
}

/// Tags of known findings (docs/dst/phase1-candidates.md).
pub const KNOWN: &[&str] = &[
    "reader-close-after-failure",
    "reader-stale-error",
    "uploader-counts-failed-write",
];

const COUNTERS: &[&str] = &[
    "reader:close-failed",
    "reader:read-cancelled",
    "reader:heal-read",
    "uploader:multipart",
    "uploader:failed-write",
    "budget:overcommitted",
    "budget:waiter-served-under-pressure",
    "budget:waiter-waited-no-room",
    "panic:propagated-to-owner",
];

#[derive(Debug, Clone)]
struct Swarm {
    readers: usize,
    ops: usize,
    cfg: SimConfig,
    perturb: PerturbConfig,
    budget: usize,
    cancel_prob: f64,
    cancel_max: u64,
    uploader: bool,
    part_size: usize,
    upload_concurrency: usize,
    writes: usize,
    pressure: Option<Pressure>,
}

/// The budget-pressure scenario: `hogs` tasks over-commit `hog` bytes for
/// `hold` each, `rounds` times, while one task waits for `want` bytes.
#[derive(Debug, Clone, Copy)]
struct Pressure {
    hogs: usize,
    hog: usize,
    want: usize,
    rounds: usize,
    hold: Duration,
}

impl Swarm {
    fn draw(sim: &Sim) -> Swarm {
        let r = &sim.streams().swarm;
        let rc = sim.cfg();
        let faulty = !rc.no_faults && r.chance(0.7);
        let p = |xs: &[f64]| if faulty { *r.pick(xs) } else { 0.0 };
        let request_size = *r.pick(&[1usize, 7, 16, 64, 4096]);
        let cfg = SimConfig {
            before: p(&[0.0, 0.02, 0.1, 0.3]),
            after: p(&[0.0, 0.02, 0.1]),
            latency: (
                *r.pick(&[0.0, 0.3, 0.8]),
                Duration::from_millis(*r.pick(&[1, 20, 300])),
            ),
            stall: (p(&[0.0, 0.0, 0.02]), Duration::from_secs(600)),
            capacity: if faulty && r.chance(0.3) {
                Some((r.range(1, 3) as usize, 0.5))
            } else {
                None
            },
            partial_batch: 0.0,
            short_read: p(&[0.0, 0.0, 0.05, 0.2]),
            unpinned: false,
            mask: Default::default(),
            hints: Some(IoHints {
                request_size,
                max_concurrency: *r.pick(&[1usize, 2, 4]),
                coalesce_gap: 0,
                max_coalesced: 1 << 20,
            }),
            background_faults: r.chance(0.7),
        };
        let budget = *r.pick(&[1usize, 64, 256, 4096, 1 << 20]);
        let pressure = r.chance(0.5).then(|| {
            let hog = r.range(1, budget as u64) as usize;
            Pressure {
                hogs: r.range(1, 3) as usize,
                hog,
                want: r.range(1, budget as u64) as usize,
                rounds: r.range(5, 60) as usize,
                hold: Duration::from_millis(*r.pick(&[1u64, 10, 100])),
            }
        });
        let readers = (r.range(1, 3) as usize).min(rc.max_clients.unwrap_or(usize::MAX));
        Swarm {
            readers,
            ops: (r.range(4, 40) as usize).min(rc.max_ops.unwrap_or(usize::MAX)),
            cfg,
            perturb: PerturbConfig {
                delay_prob: *r.pick(&[0.0, 0.1, 0.3]),
                max_delays: r.range(1, 3) as u32,
                // Panic one task the engine spawned (readahead fetch, part
                // upload) or a hog: the world's own readers, uploader and
                // pressure tasks are spawned first and are never chosen.
                panic_at: (faulty && r.chance(0.2))
                    .then(|| (readers as u64 + 2 + r.range(1, 15), r.range(1, 3))),
                max_blocking_yields: 0,
            },
            budget,
            cancel_prob: *r.pick(&[0.0, 0.05, 0.2]),
            cancel_max: *r.pick(&[2u64, 8, 30]),
            uploader: r.chance(0.6),
            part_size: *r.pick(&[1usize, 5, 16, 100]),
            upload_concurrency: *r.pick(&[1usize, 2, 4]),
            writes: r.range(0, 12) as usize,
            pressure,
        }
    }
}

struct World {
    sim: Sim,
    strict: bool,
    ctx: Arc<SimCtx>,
    budget: MemoryBudget,
    swarm: Swarm,
    findings: Mutex<BTreeMap<String, u64>>,
}

impl World {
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

    fn op_ctx(&self) -> OpContext {
        OpContext {
            id: self.sim.next_id(),
            after_effect_ok: true,
            faults_ok: true,
        }
    }

    fn cancel_at(&self) -> Option<u64> {
        let s = &self.sim.streams().schedule;
        s.chance(self.swarm.cancel_prob)
            .then(|| s.range(0, self.swarm.cancel_max))
    }
}

async fn run(sim: Sim, strict: bool) {
    cover::declare(&sim, FAULT_CLASSES);
    cover::declare(&sim, COUNTERS);
    let swarm = Swarm::draw(&sim);
    sim.set_perturb(swarm.perturb);
    sim.trace()
        .record_fmt(Tag::Note, format_args!("swarm {swarm:?}"));
    let cover = Cover::new(sim.clone());
    let ctx = SimCtx::new(sim.clone(), swarm.cfg, cover, None, None);
    let w = Arc::new(World {
        sim: sim.clone(),
        strict,
        ctx: ctx.clone(),
        budget: MemoryBudget::new(swarm.budget),
        swarm: swarm.clone(),
        findings: Mutex::new(BTreeMap::new()),
    });

    let mut tasks = Vec::new();
    for i in 0..swarm.readers {
        let w = w.clone();
        let r = sim.streams().workload.fork();
        tasks.push(fsfast_core::task::spawn(async move {
            reader_main(&w, i, r).await
        }));
    }
    let uploader = swarm.uploader.then(|| {
        let w = w.clone();
        let r = sim.streams().workload.fork();
        fsfast_core::task::spawn(async move { uploader_main(&w, r).await })
    });
    let pressure = swarm.pressure.map(|p| {
        let w = w.clone();
        fsfast_core::task::spawn(async move { pressure_main(&w, p).await })
    });

    // Faulty phase.
    let mut readers = Vec::new();
    for t in tasks {
        match t.await {
            Ok(r) => readers.push(r),
            Err(e) => task_failed(&sim, "reader", e),
        }
    }
    if let Some(t) = uploader
        && let Err(e) = t.await
    {
        task_failed(&sim, "uploader", e);
    }
    if let Some(t) = pressure
        && let Err(e) = t.await
    {
        sim.fail(format!("pressure task failed: {e}"));
    }

    // Heal phase: no faults; every reader must read correctly and close.
    // An injected task panic is a fault too (class `shutdown-panic`): the
    // engine re-raises it on the task that joins the panicked one, by
    // design (`concurrency::join_error`), which in this phase is the world
    // body itself. A panic chosen for a task the heal phase spawns would
    // therefore end the world instead of testing anything, so panic
    // injection stops with the other faults (G-4). A real panic in the heal
    // phase still fails the run ("panic in the world body").
    ctx.set_quiet(true);
    sim.set_perturb(PerturbConfig {
        panic_at: None,
        ..swarm.perturb
    });
    for mut r in readers {
        // A prefetch task that a reader spawned in the faulty phase and that
        // was panicked there is joined only now, by the heal phase's reads
        // or close, so the engine re-raises that panic here (by design, as
        // above). It ends this reader like it would have ended the reader
        // task; any other panic still fails the run.
        let idx = r.idx;
        if let Err(p) = AssertUnwindSafe(heal(&w, &mut r)).catch_unwind().await {
            owner_panicked(&sim, &format!("reader {idx} (heal phase)"), p);
        }
    }
    // Let background fetches that outlived their reader finish.
    tokio::time::sleep(Duration::from_secs(3600)).await;
    end_checks(&w);
}

/// A world task ended with `e`. The engine re-raises a panic of a task it
/// spawned on the task that joins it (`concurrency::join_error`: a panic
/// is a bug, not an I/O error), so the simulated panic of an engine task
/// legitimately ends the reader or uploader that owned it; anything else
/// is a failure.
fn task_failed(sim: &Sim, what: &str, e: tokio::task::JoinError) {
    let msg = if e.is_panic() {
        crate::world::panic_message(&*e.into_panic())
    } else {
        e.to_string()
    };
    if is_simulated_panic(&msg) {
        sometimes(sim, "panic:propagated-to-owner");
        sim.trace()
            .record_fmt(Tag::Note, format_args!("{what} ended by a re-raised {msg}"));
    } else {
        sim.fail(format!("{what} task failed: {msg}"));
    }
}

/// The world body itself, as the owner of `what`, caught the panic `p`: a
/// re-raised simulated panic is tolerated as in [`task_failed`]; any other
/// panic is resumed, so the run fails with "panic in the world body".
fn owner_panicked(sim: &Sim, what: &str, p: Box<dyn std::any::Any + Send>) {
    let msg = crate::world::panic_message(&*p);
    if !is_simulated_panic(&msg) {
        std::panic::resume_unwind(p);
    }
    sometimes(sim, "panic:propagated-to-owner");
    sim.trace()
        .record_fmt(Tag::Note, format_args!("{what} ended by a re-raised {msg}"));
}

/// Whether a panic message is the scheduler's injected panic
/// (`sched::TaskGate`).
fn is_simulated_panic(msg: &str) -> bool {
    msg.starts_with("simulated panic of task")
}

/// A reader and what the world knows about it.
struct Reader {
    idx: usize,
    reader: FileReader,
    obj: VObj,
    handle_id: u64,
    /// A close failed or was cancelled (candidate 1 check pending).
    close_failed: bool,
    rng: SimRng,
}

async fn reader_main(w: &World, idx: usize, r: SimRng) -> Reader {
    let small = [0u64, 1, 7, 100, 1000, 5000];
    let size = if r.chance(0.3) {
        *r.pick(&BOUNDARY_SIZES)
    } else {
        *r.pick(&small)
    };
    let obj = VObj {
        seed: r.next_u64(),
        size,
    };
    let hints = w.swarm.cfg.hints.unwrap_or_default();
    let name = format!("/virtual/r{idx}");
    let sim_h = w
        .ctx
        .wrap_read(Arc::new(VirtualHandle::new(&name, obj, hints)), &name);
    let handle_id = sim_h.id();
    let handle: Arc<dyn ReadHandle> = Arc::new(sim_h);
    let cache = match r.below(5) {
        0 => CacheMode::None,
        1 => CacheMode::Readahead,
        2 => CacheMode::Blocks(BlockCacheConfig {
            block_size: Some(*r.pick(&[1usize, 3, 16, 100])),
            max_blocks: *r.pick(&[1usize, 2, 4, 32]),
            prefetch: false,
        }),
        3 => CacheMode::Blocks(BlockCacheConfig {
            block_size: Some(*r.pick(&[1usize, 3, 16, 100])),
            max_blocks: *r.pick(&[1usize, 2, 4, 32]),
            prefetch: true,
        }),
        // Whole only for objects that fit in memory.
        _ if size <= 1 << 20 => CacheMode::Whole,
        _ => CacheMode::Readahead,
    };
    let cfg = ReaderConfig {
        cache,
        request_size: r.chance(0.5).then(|| *r.pick(&[1usize, 5, 32, 4096])),
        concurrency: r.chance(0.5).then(|| *r.pick(&[1usize, 2, 4])),
        min_readahead: *r.pick(&[1usize, 16, 256]),
        max_readahead: Some(*r.pick(&[16usize, 64, 1024])),
        live: None,
        budget: Some(w.budget.clone()),
    };
    w.sim.trace().record_fmt(
        Tag::Note,
        format_args!("reader {idx}: {} bytes, {cfg:?}", obj.size),
    );
    let mut rd = Reader {
        idx,
        reader: FileReader::new(handle, cfg),
        obj,
        handle_id,
        close_failed: false,
        rng: r,
    };
    for _ in 0..w.swarm.ops {
        if rd.reader.is_closed() {
            break;
        }
        reader_step(w, &mut rd, true).await;
    }
    rd
}

/// An interesting position in `obj`.
fn position(r: &SimRng, obj: &VObj) -> u64 {
    let anchor = *r.pick(&[
        0,
        1u64 << 31,
        1 << 32,
        obj.size / 2,
        obj.size.saturating_sub(40),
        obj.size,
    ]);
    anchor.saturating_sub(r.below(40)).min(obj.size + 3)
}

/// One reader operation; `faulty`: the faulty phase (cancellation and
/// close allowed).
async fn reader_step(w: &World, rd: &mut Reader, faulty: bool) {
    let r = &rd.rng;
    let choice = r.below(if faulty { 12 } else { 10 });
    let sim = &w.sim;
    match choice {
        0..=2 => {
            let to = position(r, &rd.obj);
            let res = rd.reader.seek(SeekFrom::Start(to));
            sim.trace().record_fmt(
                Tag::Note,
                format_args!(
                    "reader {} seek {to} -> {:?}",
                    rd.idx,
                    res.as_ref().map_err(|e| e.kind())
                ),
            );
            if res.is_ok() && rd.reader.tell() != to {
                w.violation(
                    "reader-seek",
                    format!(
                        "reader {}: seek({to}) left tell() at {}",
                        rd.idx,
                        rd.reader.tell()
                    ),
                );
            }
        }
        3..=9 => {
            let n = *r.pick(&[0usize, 1, 3, 17, 64, 300, 5000]);
            let into = r.chance(0.3);
            let before = rd.reader.tell();
            let shorts = w.ctx.short_reads();
            let ctx = w.op_ctx();
            let cancel = if faulty { w.cancel_at() } else { None };
            let reader = &mut rd.reader;
            let out = sim
                .op(ctx, cancel, async move {
                    if into {
                        let mut buf = vec![0u8; n];
                        reader.read_into(&mut buf).await.map(|k| {
                            buf.truncate(k);
                            Bytes::from(buf)
                        })
                    } else {
                        reader.read(Some(n)).await
                    }
                })
                .await;
            let Some(res) = out.value else {
                sometimes(sim, "reader:read-cancelled");
                sometimes(sim, "fault:cancellation");
                sim.trace()
                    .record_fmt(Tag::Note, format_args!("reader {} read cancelled", rd.idx));
                return;
            };
            if !faulty {
                sometimes(sim, "reader:heal-read");
            }
            match res {
                Ok(d) => {
                    let short_injected = w.ctx.short_reads() != shorts;
                    let want = (n as u64).min(rd.obj.size.saturating_sub(before));
                    // read_into returns what fits; read(n) returns n bytes
                    // unless at EOF (fsspec semantics).
                    let wrong = rd.obj.check(before, &d);
                    sim.trace().record_fmt(
                        Tag::Note,
                        format_args!(
                            "reader {} read({n}) at {before} -> {} bytes",
                            rd.idx,
                            d.len()
                        ),
                    );
                    if let Some(bad) = wrong {
                        w.violation(
                            "reader-integrity",
                            format!(
                                "reader {} ({} bytes, {:?}): read of {n} at {before} returned {} bytes, wrong from offset {bad}",
                                rd.idx,
                                rd.obj.size,
                                rd.reader.cache_mode(),
                                d.len()
                            ),
                        );
                    } else if d.len() as u64 != want {
                        let tag = if short_injected {
                            "reader-short-read-accepted"
                        } else {
                            "reader-length"
                        };
                        w.violation(
                            tag,
                            format!(
                                "reader {} ({} bytes, {:?}): read of {n} at {before} returned {} bytes, expected {want}{}",
                                rd.idx,
                                rd.obj.size,
                                rd.reader.cache_mode(),
                                d.len(),
                                if short_injected { " (a handle read_at returned fewer bytes than asked and the reader passed it on)" } else { "" }
                            ),
                        );
                    } else if rd.reader.tell() != before + d.len() as u64 {
                        w.violation(
                            "reader-position",
                            format!(
                                "reader {}: after reading {} bytes at {before}, tell() is {}",
                                rd.idx,
                                d.len(),
                                rd.reader.tell()
                            ),
                        );
                    }
                }
                Err(e) => {
                    sim.trace().record_fmt(
                        Tag::Note,
                        format_args!(
                            "reader {} read({n}) at {before} -> Err({:?})",
                            rd.idx,
                            e.kind()
                        ),
                    );
                    if !faulty {
                        // Retry once: success means the error was stale (an
                        // earlier failure kept in the reader), not a lasting
                        // inability to read.
                        let retry = match rd.reader.seek(SeekFrom::Start(before)) {
                            Ok(_) => rd.reader.read(Some(n)).await,
                            Err(e) => Err(e),
                        };
                        let fresh = retry
                            .as_ref()
                            .is_ok_and(|d| rd.obj.check(before, d).is_none());
                        if fresh {
                            w.violation(
                                "reader-stale-error",
                                format!(
                                    "reader {} ({} bytes, {:?}): with faults off, read of {n} at {before} failed with an error from an earlier fault ({e}); the same read retried succeeds",
                                    rd.idx,
                                    rd.obj.size,
                                    rd.reader.cache_mode()
                                ),
                            );
                            return;
                        }
                        w.violation(
                            "reader-heal",
                            format!(
                                "reader {} ({} bytes, {:?}): with faults off, read of {n} at {before} failed: {e}",
                                rd.idx,
                                rd.obj.size,
                                rd.reader.cache_mode()
                            ),
                        );
                    }
                }
            }
        }
        _ => {
            // Close during the faulty phase.
            let ctx = w.op_ctx();
            let cancel = w.cancel_at();
            let reader = &mut rd.reader;
            let out = sim.op(ctx, cancel, reader.close()).await;
            let failed = !matches!(out.value, Some(Ok(())));
            if failed {
                sometimes(sim, "reader:close-failed");
                rd.close_failed = true;
            }
            sim.trace().record_fmt(
                Tag::Note,
                format_args!(
                    "reader {} close -> {:?}",
                    rd.idx,
                    out.value.as_ref().map(|r| r.as_ref().map_err(|e| e.kind()))
                ),
            );
        }
    }
}

async fn heal(w: &World, rd: &mut Reader) {
    if !rd.reader.is_closed() {
        for _ in 0..rd.rng.range(1, 4) {
            reader_step(w, rd, false).await;
        }
        // Reads after a close must fail (and only then).
    } else {
        let res = rd.reader.read(Some(1)).await;
        if !res
            .as_ref()
            .is_err_and(|e| e.kind() == ErrorKind::InvalidInput)
        {
            w.violation(
                "reader-read-after-close",
                format!("reader {}: read after close returned {res:?}", rd.idx),
            );
        }
    }
    let r = rd.reader.close().await;
    let rec = w.ctx.registry.get(rd.handle_id);
    let closed = rec.as_ref().is_some_and(|r| r.finished);
    if r.is_err() {
        w.violation(
            "reader-heal",
            format!("reader {}: with faults off, close() failed: {r:?}", rd.idx),
        );
    } else if !closed {
        if rd.close_failed {
            w.violation(
                "reader-close-after-failure",
                format!(
                    "reader {}: an earlier close() failed or was cancelled; a second close() returned Ok without closing the handle ({} close calls reached it)",
                    rd.idx,
                    rec.map_or(0, |r| r.close_calls)
                ),
            );
        } else {
            w.violation(
                "reader-close",
                format!(
                    "reader {}: close() returned Ok but the handle was never closed",
                    rd.idx
                ),
            );
        }
    }
}

/// An in-memory part sink: the service side of a multipart upload.
#[derive(Default)]
struct MemSink {
    parts: Mutex<BTreeMap<u32, Bytes>>,
}

#[fsfast_core::async_trait]
impl PartSink for MemSink {
    type Outcome = u32;

    async fn upload_part(&self, part_number: u32, data: Bytes) -> Result<u32> {
        self.parts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(part_number, data);
        Ok(part_number)
    }
}

async fn uploader_main(w: &World, r: SimRng) {
    let sim = &w.sim;
    let inner = Arc::new(MemSink::default());
    let sink = Arc::new(SimPartSink::new(inner.clone(), w.ctx.clone()));
    let cfg = UploadConfig {
        part_size: w.swarm.part_size,
        min_part_size: 1,
        max_part_size: w.swarm.part_size * 4,
        max_parts: 10_000,
        concurrency: w.swarm.upload_concurrency,
        expected_size: None,
        budget: Some(w.budget.clone()),
    };
    let mut up = match PartUploader::new(sink.clone(), cfg) {
        Ok(u) => u,
        Err(e) => {
            sim.fail(format!("uploader config: {e}"));
            return;
        }
    };
    let data = sim.streams().data.fork();
    let mut accepted: Vec<u8> = Vec::new();
    let mut failed = false;
    for _ in 0..w.swarm.writes {
        let chunk = Bytes::from(data.bytes(r.range(0, 3 * w.swarm.part_size as u64) as usize));
        let ctx = w.op_ctx();
        let cancel = w.cancel_at();
        let up_ref = &mut up;
        let c = chunk.clone();
        let out = sim
            .op(ctx, cancel, async move { up_ref.write(c).await })
            .await;
        match out.value {
            Some(Ok(())) => {
                if failed {
                    w.violation(
                        "uploader-sticky",
                        "a write succeeded after an earlier write failed or was cancelled".into(),
                    );
                }
                accepted.extend_from_slice(&chunk);
            }
            Some(Err(e)) => {
                sometimes(sim, "uploader:failed-write");
                sim.trace()
                    .record_fmt(Tag::Note, format_args!("upload write failed: {e}"));
                if !failed && up.bytes_written() != accepted.len() as u64 {
                    w.violation(
                        "uploader-counts-failed-write",
                        format!(
                            "bytes_written() is {} after a failed write of {} bytes; only {} bytes were accepted",
                            up.bytes_written(),
                            chunk.len(),
                            accepted.len()
                        ),
                    );
                }
                failed = true;
            }
            // Cancelled before its first poll: the write never started.
            None if out.inner_polls == 0 => {}
            None => {
                sometimes(sim, "fault:cancellation");
                failed = true;
            }
        }
    }
    let ctx = w.op_ctx();
    let res = sim
        .op(ctx, None, up.finish())
        .await
        .value
        .expect("not cancelled");
    let log = sink.log();
    match res {
        Ok(UploadResult::Single(d)) => {
            if failed {
                w.violation(
                    "uploader-sticky",
                    "finish() succeeded after a failed or cancelled write".into(),
                );
            } else if d[..] != accepted[..] {
                w.violation(
                    "uploader-integrity",
                    format!(
                        "single-part result of {} bytes, {} written",
                        d.len(),
                        accepted.len()
                    ),
                );
            }
        }
        Ok(UploadResult::Multipart(parts)) => {
            sometimes(sim, "uploader:multipart");
            if failed {
                w.violation(
                    "uploader-sticky",
                    "finish() succeeded after a failed or cancelled write".into(),
                );
                return;
            }
            let applied = inner
                .parts
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let mut all = Vec::new();
            let mut off = 0u64;
            for (i, p) in parts.iter().enumerate() {
                let d = applied.get(&p.part_number).cloned().unwrap_or_default();
                if p.part_number as usize != i + 1
                    || p.offset != off
                    || p.size != d.len() as u64
                    || p.outcome != p.part_number
                {
                    w.violation(
                        "uploader-parts",
                        format!(
                            "part {i}: {:?} vs applied {} bytes at {off}",
                            (p.part_number, p.offset, p.size),
                            d.len()
                        ),
                    );
                }
                off += d.len() as u64;
                all.extend_from_slice(&d);
            }
            if all != accepted {
                w.violation(
                    "uploader-integrity",
                    format!(
                        "parts hold {} bytes, {} were written",
                        all.len(),
                        accepted.len()
                    ),
                );
            }
            for (n, a) in &log.attempts {
                let inj = log.injected.get(n).copied().unwrap_or(0);
                if *a > 1 + inj {
                    w.violation(
                        "uploader-duplicate-part",
                        format!("part {n} was uploaded {a} times with {inj} injected failures"),
                    );
                }
            }
        }
        Err(e) => {
            sim.trace()
                .record_fmt(Tag::Note, format_args!("upload finish failed: {e}"));
        }
    }
}

async fn pressure_main(w: &World, p: Pressure) {
    let sim = &w.sim;
    // A budget of its own: the readers' cached bytes would otherwise hide
    // the room the waiter is owed.
    let pool = MemoryBudget::new(w.swarm.budget);
    let done = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut hogs = Vec::new();
    for h in 0..p.hogs {
        let budget = pool.clone();
        let done = done.clone();
        let sim2 = sim.clone();
        let r = sim.streams().schedule.fork();
        hogs.push(fsfast_core::task::spawn(async move {
            for round in 0..p.rounds {
                let g = budget.force_acquire(p.hog);
                sim2.trace().record_fmt(
                    Tag::Note,
                    format_args!(
                        "hog {h} round {round}: forced {}, in use {}, available {}",
                        p.hog,
                        budget.in_use(),
                        budget.available()
                    ),
                );
                if budget.is_overcommitted() {
                    sometimes(&sim2, "budget:overcommitted");
                }
                tokio::time::sleep(p.hold.mul_f64(r.range(50, 150) as f64 / 100.0)).await;
                drop(g);
                for _ in 0..r.range(0, 3) {
                    tokio::task::yield_now().await;
                }
            }
            done.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }));
    }
    // Let the hogs start, then wait politely.
    tokio::task::yield_now().await;
    let budget = pool.clone();
    sim.trace()
        .record_fmt(Tag::Note, format_args!("waiter: acquire({})", p.want));
    let g = budget.acquire(p.want).await;
    sim.trace().record_fmt(
        Tag::Note,
        format_args!("waiter: granted {} (in use {})", p.want, budget.in_use()),
    );
    let hogs_done = done.load(std::sync::atomic::Ordering::Relaxed);
    drop(g);
    for t in hogs {
        let _ = t.await;
    }
    let served_under_pressure = hogs_done < p.hogs;
    if served_under_pressure {
        sometimes(sim, "budget:waiter-served-under-pressure");
    }
    // There was room for the waiter whenever at most `hogs - 1` hogs held
    // their bytes (the hogs pause between rounds): a fair semaphore serves
    // it before the hogs finish.
    let room = (p.hogs - 1) * p.hog + p.want <= w.swarm.budget;
    sim.trace().record_fmt(
        Tag::Note,
        format_args!("pressure {p:?}: waiter served before hogs finished: {served_under_pressure}, room {room}"),
    );
    if !room && !served_under_pressure {
        // The hogs always over-commit together: forced over-commit has
        // priority over polite waiters by design (docs/dst/phase1-candidates.md).
        sometimes(sim, "budget:waiter-waited-no-room");
    }
    if room && !served_under_pressure && p.rounds >= 20 {
        w.violation(
            "budget-acquire-starved",
            format!(
                "acquire({}) on a {}-byte budget waited until all {} force_acquire({}) tasks finished their {} rounds, although {} bytes were free whenever one of them paused",
                p.want,
                w.swarm.budget,
                p.hogs,
                p.hog,
                p.rounds,
                w.swarm.budget.saturating_sub((p.hogs - 1) * p.hog)
            ),
        );
    }
}

fn end_checks(w: &World) {
    if w.budget.in_use() != 0 || w.budget.available() != w.swarm.budget {
        w.violation(
            "budget-leak",
            format!(
                "at quiescence the budget has {} bytes in use and {} of {} available",
                w.budget.in_use(),
                w.budget.available(),
                w.swarm.budget
            ),
        );
    }
    for (id, rec) in w.ctx.registry.live() {
        if rec.kind == crate::handles::HandleKind::Read {
            w.violation(
                "read-handle-leak",
                format!(
                    "read handle {id} ({:?}) neither closed nor dropped at the end",
                    rec.path
                ),
            );
        }
    }
    let f = w.findings.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if !f.is_empty() {
        w.sim
            .trace()
            .record_fmt(Tag::Note, format_args!("known findings {f:?}"));
    }
}
