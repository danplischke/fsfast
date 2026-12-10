//! Schedule exploration (docs/DST_PLAN.md section 4.1): poll perturbation
//! through the spawn seam, per-world task ordinals, operation futures with
//! perturbation and cancellation by poll count, and the deterministic
//! executor for blocking closures.
//!
//! A perturbed future may be polled later than it was woken, which
//! production can always do too, so perturbation cannot create behaviour
//! production could not show; it only reorders tasks at their await points.

use std::cell::Cell;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};

use fsfast_core::blocking::{BlockingHook, BlockingJob, BlockingKind};
use fsfast_core::task::{PollGate, SpawnHook, SpawnInfo, SpawnKind};

use crate::trace::Tag;
use crate::world::Shared;

/// How futures are perturbed. Drawn per seed by the world (swarm), so it
/// lives behind a lock in [`Shared`] and may change during a run.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PerturbConfig {
    /// Probability that a poll is preceded by skipped polls.
    pub delay_prob: f64,
    /// Maximum number of skipped polls in a row.
    pub max_delays: u32,
    /// Panic the task with this ordinal at this poll index (shutdown and
    /// panic family; used by tests).
    pub panic_at: Option<(u64, u64)>,
    /// Maximum number of scheduler yields before a blocking job runs.
    pub max_blocking_yields: u32,
}

impl Default for PerturbConfig {
    fn default() -> Self {
        PerturbConfig {
            delay_prob: 0.0,
            max_delays: 0,
            panic_at: None,
            max_blocking_yields: 0,
        }
    }
}

/// The delay decision shared by task gates and operation futures.
#[derive(Debug, Default)]
struct DelayState {
    left: u32,
    decided: bool,
}

impl DelayState {
    /// `true`: skip this poll (the caller wakes itself).
    fn skip(&mut self, shared: &Shared) -> bool {
        if self.left == 0 && !self.decided {
            self.decided = true;
            let p = shared.perturb();
            if p.delay_prob > 0.0
                && p.max_delays > 0
                && shared.streams.schedule.chance(p.delay_prob)
            {
                self.left = shared.streams.schedule.range(1, u64::from(p.max_delays)) as u32;
            }
        }
        if self.left > 0 {
            self.left -= 1;
            return true;
        }
        self.decided = false;
        false
    }
}

/// The world's [`SpawnHook`]: numbers every task spawned through the seam
/// with a per-world ordinal and wraps it in a perturbing [`PollGate`].
pub(crate) struct SimSpawnHook {
    pub(crate) shared: Arc<Shared>,
    next: AtomicU64,
}

impl SimSpawnHook {
    pub(crate) fn new(shared: Arc<Shared>) -> Self {
        SimSpawnHook {
            shared,
            next: AtomicU64::new(1),
        }
    }
}

fn location_hash(loc: &std::panic::Location<'_>) -> u64 {
    crate::rng::fnv1a(
        crate::rng::FNV_OFFSET ^ u64::from(loc.line()),
        loc.file().as_bytes(),
    )
}

impl SpawnHook for SimSpawnHook {
    fn on_spawn(&self, info: SpawnInfo) -> Option<Box<dyn PollGate>> {
        let ordinal = self.next.fetch_add(1, Ordering::Relaxed);
        let kind = u64::from(info.kind != SpawnKind::Spawn);
        let loc = info.location;
        self.shared
            .trace
            .record(Tag::Spawn, &[ordinal, kind, location_hash(loc)], || {
                format!(
                    "task {ordinal} {:?} at {}:{}",
                    info.kind,
                    loc.file(),
                    loc.line()
                )
            });
        self.shared.stats_mut().tasks_spawned += 1;
        Some(Box::new(TaskGate {
            shared: self.shared.clone(),
            ordinal,
            polls: 0,
            delay: DelayState::default(),
        }))
    }
}

struct TaskGate {
    shared: Arc<Shared>,
    ordinal: u64,
    polls: u64,
    delay: DelayState,
}

impl PollGate for TaskGate {
    fn before_poll(&mut self, cx: &mut Context<'_>) -> Poll<()> {
        self.shared.tick();
        if self.delay.skip(&self.shared) {
            self.shared.trace.record(Tag::Delay, &[self.ordinal], || {
                format!("task {}", self.ordinal)
            });
            cx.waker().wake_by_ref();
            return Poll::Pending;
        }
        self.polls += 1;
        if self.shared.perturb().panic_at == Some((self.ordinal, self.polls)) {
            *self
                .shared
                .stats_mut()
                .sometimes
                .entry("fault:shutdown-panic".to_owned())
                .or_default() += 1;
            panic!(
                "simulated panic of task {} at poll {}",
                self.ordinal, self.polls
            );
        }
        let (o, n) = (self.ordinal, self.polls);
        self.shared
            .trace
            .record(Tag::Poll, &[o, n], || format!("task {o} poll {n}"));
        Poll::Ready(())
    }
}

/// The operation whose future is being polled on this thread, for code that
/// must attribute effects (injected faults) to a client operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpContext {
    /// The operation id in the history.
    pub id: u64,
    /// Whether a fault wrapper may inject an error *after* the operation's
    /// effect (only for operations that are a single backend call).
    pub after_effect_ok: bool,
    /// Whether faults may be injected at all.
    pub faults_ok: bool,
}

thread_local! {
    static CURRENT_OP: Cell<Option<OpContext>> = const { Cell::new(None) };
    static CANCELLING: Cell<bool> = const { Cell::new(false) };
}

/// Whether the operation future being dropped on this thread is being
/// cancelled by the driver (cancellation by poll count), so that probes
/// dropped mid-await can tell a driver cancellation from an internal drop
/// (a `select!` losing branch, a stream dropped on an early return).
pub fn cancelling() -> bool {
    CANCELLING.with(Cell::get)
}

/// The operation being polled on this thread, if any.
pub fn current_op() -> Option<OpContext> {
    CURRENT_OP.with(Cell::get)
}

struct OpScope(Option<OpContext>);

impl Drop for OpScope {
    fn drop(&mut self) {
        CURRENT_OP.with(|c| c.set(self.0));
    }
}

/// A client-operation future: perturbed like a gated task, and dropped
/// at its poll number `cancel_at + 1` when it has not finished by then
/// (cancellation by poll count; `0` drops it before its first poll).
/// Resolves to `None` when cancelled.
pub struct OpFuture<'a, T> {
    shared: Arc<Shared>,
    inner: Option<Pin<Box<dyn Future<Output = T> + Send + 'a>>>,
    ctx: OpContext,
    delay: DelayState,
    polls: u64,
    inner_polls: u64,
    cancel_at: Option<u64>,
}

impl<'a, T> OpFuture<'a, T> {
    pub(crate) fn new(
        shared: Arc<Shared>,
        ctx: OpContext,
        cancel_at: Option<u64>,
        fut: impl Future<Output = T> + Send + 'a,
    ) -> Self {
        OpFuture {
            shared,
            inner: Some(Box::pin(fut)),
            ctx,
            delay: DelayState::default(),
            polls: 0,
            inner_polls: 0,
            cancel_at,
        }
    }
}

/// What an [`OpFuture`] resolved to.
#[derive(Debug)]
pub struct OpResult<T> {
    /// `None` when the operation was cancelled.
    pub value: Option<T>,
    /// Polls of the operation future (including skipped ones).
    pub polls: u64,
    /// Polls that reached the operation itself.
    pub inner_polls: u64,
}

impl<T> Future for OpFuture<'_, T> {
    type Output = OpResult<T>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<OpResult<T>> {
        let this = &mut *self;
        this.shared.tick();
        this.polls += 1;
        if this.cancel_at.is_some_and(|n| this.polls > n) {
            // Drop the operation where it stands: every await point (and the
            // instant before its first poll, `cancel_at == 0`) is a
            // cancellation point.
            let prev = CURRENT_OP.with(|c| c.replace(Some(this.ctx)));
            let scope = OpScope(prev);
            CANCELLING.with(|c| c.set(true));
            this.inner = None;
            CANCELLING.with(|c| c.set(false));
            drop(scope);
            let (id, n) = (this.ctx.id, this.polls);
            this.shared
                .trace
                .record(Tag::Cancel, &[id, n], || format!("op {id} at poll {n}"));
            return Poll::Ready(OpResult {
                value: None,
                polls: this.polls,
                inner_polls: this.inner_polls,
            });
        }
        if this.delay.skip(&this.shared) {
            this.shared
                .trace
                .record(Tag::Delay, &[u64::MAX, this.ctx.id], || {
                    format!("op {}", this.ctx.id)
                });
            cx.waker().wake_by_ref();
            return Poll::Pending;
        }
        let Some(inner) = this.inner.as_mut() else {
            panic!("OpFuture polled after completion");
        };
        this.inner_polls += 1;
        let prev = CURRENT_OP.with(|c| c.replace(Some(this.ctx)));
        let scope = OpScope(prev);
        let r = inner.as_mut().poll(cx);
        drop(scope);
        match r {
            Poll::Ready(v) => {
                this.inner = None;
                Poll::Ready(OpResult {
                    value: Some(v),
                    polls: this.polls,
                    inner_polls: this.inner_polls,
                })
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

/// The world's [`BlockingHook`]: a closure that production would run on
/// the blocking pool or a new thread becomes a task on the world's runtime
/// that runs after a seeded number of scheduler yields, so its completion
/// is a deterministic step of the schedule. The closure itself runs on the
/// world thread (inline), which is enough until the baton scheduler of
/// section 8.6 exists; dropped with the runtime, it is never run and the
/// awaiting future sees `ErrorKind::Cancelled`, as in production.
pub(crate) struct SimBlocking {
    pub(crate) shared: Arc<Shared>,
}

impl BlockingHook for SimBlocking {
    fn spawn(&self, kind: BlockingKind, job: BlockingJob) {
        let max = self.shared.perturb().max_blocking_yields;
        let yields = self.shared.streams.schedule.below(u64::from(max) + 1);
        let k = u64::from(kind == BlockingKind::Thread);
        self.shared.trace.record(Tag::Blocking, &[k, yields], || {
            format!("{kind:?} job after {yields} yields")
        });
        self.shared.stats_mut().blocking_jobs += 1;
        match tokio::runtime::Handle::try_current() {
            Ok(h) => {
                // dst-allow(task-spawn): the simulator's own executor.
                #[allow(clippy::disallowed_methods)]
                drop(h.spawn(async move {
                    for _ in 0..yields {
                        tokio::task::yield_now().await;
                    }
                    job();
                }));
            }
            // Outside the runtime (a destructor after shutdown): run now.
            Err(_) => job(),
        }
    }
}
