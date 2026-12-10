//! The task-spawn seam: every task fsfast spawns goes through here.
//!
//! Determinism contract (docs/dst/contract.md): production code does not
//! call `tokio::spawn`, `Handle::spawn` or `JoinSet::spawn` directly; it
//! calls [`spawn`], [`spawn_on`] or [`spawn_into`]. Under simulation the
//! simulator's [`SpawnHook`] sees every spawn (to number tasks with
//! per-world ordinals, which tokio's process-global task ids are not) and
//! may wrap the task in a [`PollGate`] that delays polls (poll perturbation,
//! docs/DST_PLAN.md section 4.1). A gate can only make a task run later than
//! it was woken, which production can always do too, so it cannot create
//! behaviour production could not show.
//!
//! Cost: without the `sim` feature [`spawn`] *is* `tokio::spawn` (inlined,
//! same future type, no wrapper). With the feature and no hook installed it
//! is one thread-local read, then the same `tokio::spawn`. Only an installed
//! hook adds a wrapper (one boxed gate per task).

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

use tokio::runtime::Handle;
use tokio::task::{AbortHandle, JoinHandle, JoinSet};

/// Spawn `fut` on the current tokio runtime (`tokio::spawn`).
///
/// # Panics
/// Outside a tokio runtime, like `tokio::spawn`.
#[inline]
#[track_caller]
pub fn spawn<F>(fut: F) -> JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    #[cfg(feature = "sim")]
    if let Some(h) = slot::current() {
        #[allow(clippy::disallowed_methods)] // this is the seam
        return tokio::spawn(gated(&*h, SpawnKind::Spawn, fut));
    }
    #[allow(clippy::disallowed_methods)] // this is the seam
    tokio::spawn(fut)
}

/// Spawn `fut` on the runtime behind `handle` (`Handle::spawn`).
#[inline]
#[track_caller]
pub fn spawn_on<F>(handle: &Handle, fut: F) -> JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    #[cfg(feature = "sim")]
    if let Some(h) = slot::current() {
        #[allow(clippy::disallowed_methods)] // this is the seam
        return handle.spawn(gated(&*h, SpawnKind::Spawn, fut));
    }
    #[allow(clippy::disallowed_methods)] // this is the seam
    handle.spawn(fut)
}

/// Spawn `fut` into `set` (`JoinSet::spawn`).
///
/// # Panics
/// Outside a tokio runtime, like `JoinSet::spawn`.
#[inline]
#[track_caller]
pub fn spawn_into<T, F>(set: &mut JoinSet<T>, fut: F) -> AbortHandle
where
    F: Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    #[cfg(feature = "sim")]
    if let Some(h) = slot::current() {
        #[allow(clippy::disallowed_methods)] // this is the seam
        return set.spawn(gated(&*h, SpawnKind::Spawn, fut));
    }
    #[allow(clippy::disallowed_methods)] // this is the seam
    set.spawn(fut)
}

/// Wrap a future that is *not* spawned but should still be perturbed under
/// simulation (for example a client operation a simulation driver polls).
/// Without an installed hook the wrapper only forwards `poll`.
#[inline]
#[track_caller]
pub fn wrap<F: Future>(fut: F) -> Gated<F> {
    #[cfg(feature = "sim")]
    if let Some(h) = slot::current() {
        return gated(&*h, SpawnKind::Wrap, fut);
    }
    Gated {
        #[cfg(feature = "sim")]
        gate: None,
        inner: fut,
    }
}

#[cfg(not(feature = "sim"))]
pin_project_lite::pin_project! {
    /// A future, optionally preceded on each poll by a simulator's
    /// `PollGate` (feature `sim`). Returned by [`wrap`]. Without the
    /// feature it only forwards `poll`.
    #[must_use = "futures do nothing unless polled"]
    pub struct Gated<F> {
        #[pin]
        inner: F,
    }
}

#[cfg(feature = "sim")]
pin_project_lite::pin_project! {
    /// A future, optionally preceded on each poll by a simulator's
    /// [`PollGate`]. Returned by [`wrap`].
    #[must_use = "futures do nothing unless polled"]
    pub struct Gated<F> {
        gate: Option<Box<dyn PollGate>>,
        #[pin]
        inner: F,
    }
}

impl<F: Future> Future for Gated<F> {
    type Output = F::Output;

    #[inline]
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        let this = self.project();
        #[cfg(feature = "sim")]
        if let Some(g) = this.gate.as_mut() {
            std::task::ready!(g.before_poll(cx));
        }
        this.inner.poll(cx)
    }
}

impl<F> std::fmt::Debug for Gated<F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Gated").finish_non_exhaustive()
    }
}

#[cfg(feature = "sim")]
pub use sim_impl::*;

#[cfg(feature = "sim")]
mod slot {
    crate::sim::hook_slot!(super::SpawnHook);
}

/// Whether a simulator installed this seam's hook on the current thread
/// (`sim::in_world`).
#[cfg(feature = "sim")]
pub(crate) fn sim_installed() -> bool {
    slot::current().is_some()
}

#[cfg(feature = "sim")]
#[track_caller]
fn gated<F: Future>(hook: &dyn SpawnHook, kind: SpawnKind, fut: F) -> Gated<F> {
    let gate = hook.on_spawn(SpawnInfo {
        kind,
        location: std::panic::Location::caller(),
    });
    Gated { gate, inner: fut }
}

#[cfg(feature = "sim")]
mod sim_impl {
    use std::sync::Arc;
    use std::task::{Context, Poll};

    use crate::sim::HookGuard;

    /// How a future reached the spawn seam.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    #[non_exhaustive]
    pub enum SpawnKind {
        /// [`super::spawn`], [`super::spawn_on`] or [`super::spawn_into`].
        Spawn,
        /// [`super::wrap`] (not spawned).
        Wrap,
    }

    /// What the hook learns about a spawn.
    #[derive(Debug, Clone, Copy)]
    #[non_exhaustive]
    pub struct SpawnInfo {
        /// Spawned or only wrapped.
        pub kind: SpawnKind,
        /// The source location of the spawn call (stable across runs, so
        /// usable in a trace).
        pub location: &'static std::panic::Location<'static>,
    }

    /// The simulator's view of task creation (feature `sim`).
    pub trait SpawnHook: Send + Sync + 'static {
        /// Called once per spawn through the seam, on the spawning thread,
        /// before the task exists. Returning a gate wraps the task's polls.
        fn on_spawn(&self, info: SpawnInfo) -> Option<Box<dyn PollGate>>;
    }

    /// Runs before every poll of one gated task.
    pub trait PollGate: Send + 'static {
        /// `Ready(())`: poll the task now. `Pending`: skip this poll; the
        /// gate must arrange a wake-up (typically `cx.waker().wake_by_ref()`)
        /// or the task never runs again. A gate may also panic to simulate a
        /// task panic at this poll.
        fn before_poll(&mut self, cx: &mut Context<'_>) -> Poll<()>;
    }

    /// Route spawns on this thread through `hook` until the guard is
    /// dropped.
    pub fn install_spawn_hook(hook: Arc<dyn SpawnHook>) -> HookGuard {
        super::slot::install_slot(Some(hook))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn production_spawns_behave_like_tokio() {
        assert_eq!(spawn(async { 1 + 1 }).await.unwrap(), 2);
        let h = Handle::current();
        assert_eq!(spawn_on(&h, async { 3 }).await.unwrap(), 3);
        let mut set = JoinSet::new();
        for i in 0..4 {
            spawn_into(&mut set, async move { i });
        }
        let mut got = set.join_all().await;
        got.sort_unstable();
        assert_eq!(got, vec![0, 1, 2, 3]);
        assert_eq!(wrap(async { 9 }).await, 9);
        // Aborting works through the returned handles.
        let h = spawn(std::future::pending::<()>());
        h.abort();
        assert!(h.await.unwrap_err().is_cancelled());
    }

    #[cfg(feature = "sim")]
    #[tokio::test]
    async fn installed_hook_sees_spawns_and_gates_polls() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        #[derive(Default)]
        struct Hook {
            spawns: AtomicUsize,
            wraps: AtomicUsize,
            skipped: Arc<AtomicUsize>,
        }
        struct SkipFirst(bool, Arc<AtomicUsize>);
        impl PollGate for SkipFirst {
            fn before_poll(&mut self, cx: &mut Context<'_>) -> Poll<()> {
                if std::mem::replace(&mut self.0, false) {
                    self.1.fetch_add(1, Ordering::SeqCst);
                    cx.waker().wake_by_ref();
                    return Poll::Pending;
                }
                Poll::Ready(())
            }
        }
        impl SpawnHook for Hook {
            fn on_spawn(&self, info: SpawnInfo) -> Option<Box<dyn PollGate>> {
                assert!(info.location.file().ends_with("task.rs"));
                match info.kind {
                    SpawnKind::Spawn => self.spawns.fetch_add(1, Ordering::SeqCst),
                    SpawnKind::Wrap => self.wraps.fetch_add(1, Ordering::SeqCst),
                };
                Some(Box::new(SkipFirst(true, self.skipped.clone())))
            }
        }

        let hook = Arc::new(Hook::default());
        let g = install_spawn_hook(hook.clone());
        assert_eq!(spawn(async { 1 }).await.unwrap(), 1);
        assert_eq!(spawn_on(&Handle::current(), async { 2 }).await.unwrap(), 2);
        let mut set = JoinSet::new();
        spawn_into(&mut set, async { 3 });
        assert_eq!(set.join_next().await.unwrap().unwrap(), 3);
        assert_eq!(wrap(async { 4 }).await, 4);
        assert_eq!(hook.spawns.load(Ordering::SeqCst), 3);
        assert_eq!(hook.wraps.load(Ordering::SeqCst), 1);
        assert_eq!(hook.skipped.load(Ordering::SeqCst), 4);
        drop(g);
        // Uninstalled: not seen any more.
        spawn(async {}).await.unwrap();
        assert_eq!(hook.spawns.load(Ordering::SeqCst), 3);
    }
}
