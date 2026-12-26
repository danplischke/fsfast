//! The process-wide tokio runtime and the bridges from Python into Rust
//! futures (docs/PLAN.md §4.4).
//!
//! * **One runtime per process**, a multi-thread tokio runtime built lazily
//!   on first use ([`runtime`]). Worker threads default to the CPU count;
//!   `FSFAST_WORKER_THREADS` and `FSFAST_MAX_BLOCKING_THREADS` override the
//!   worker and blocking-pool sizes.
//! * **Fork safety.** A forked child inherits the parent's runtime object but
//!   none of its threads. Using it would hang and dropping it would join
//!   threads that do not exist, so the child leaks it (`mem::forget`) and
//!   builds a new one: eagerly from `os.register_at_fork(after_in_child=...)`
//!   ([`after_fork_child`]) and, for forks that bypass Python's hooks, on
//!   first use, because a `pthread_atfork` handler counts every fork
//!   ([`fork_generation`]; an atomic load per call instead of a `getpid`
//!   system call).
//!   Runtimes are kept by generation ([`Generations`]): reading takes no
//!   lock, and the one taken to add a runtime is never held across a fork.
//!   Locks inside backends are kept out of the child by the fork
//!   gate ([`crate::gate`]): the `before` hook ([`before_fork`]) waits until
//!   no backend future is being polled.
//! * **Sync calls** ([`block_on`], [`block_on_inline`]) detach from the
//!   interpreter (release the GIL), drive the future on the calling thread
//!   with a minimal executor —
//!   no thread hop, no asyncio, no per-call timer — and wake every
//!   [`SIGNAL_CHECK_INTERVAL`] to run `PyErr_CheckSignals`, so Ctrl-C
//!   interrupts a long operation (the future is then dropped, i.e.
//!   cancelled, and the `KeyboardInterrupt` propagates). For single
//!   operations the executor also lets backends run short blocking steps
//!   (local `stat`/`open`/small reads and writes) inline on the calling
//!   thread through `fsfast_core::blocking`, so a local `info()` costs no
//!   thread hop at all.
//! * **Async calls** ([`spawn_async`]) poll the operation on the event-loop
//!   thread first (an already-resolved future when it completes, possibly
//!   after a bounded busy-wait for a short blocking step) and otherwise
//!   resolve the asyncio future from the loop's own selector through an
//!   eventfd completion queue (see the section comment before
//!   [`spawn_async`]). Loops that cannot watch descriptors get a tokio task
//!   and `call_soon_threadsafe` instead ([`future_into_py`]).
//! * **Abandoned loops.** A loop that is closed, or collected, under pending
//!   calls will never deliver them, and a call that waits for a server may
//!   never end by itself: its concurrency permits would stay taken. So every
//!   pending call is listed with its loop's [`Completer`], and whatever the
//!   loop drops when it closes (the reader callback; without one, a timer)
//!   ends them all ([`Completer::shut_down`]). That object is also the only
//!   one that owns the awaiting futures on the Rust side, and it shows them
//!   to the garbage collector, so an unclosed loop that nothing else refers
//!   to is collected, and closed, as usual.
//! * **Switches** (read once per process, for diagnosis and for measuring
//!   what each mechanism saves; see `tests/python/bench_overhead.py
//!   --compare`): `FSFAST_SYNC_INLINE=0` (no inline blocking steps in sync
//!   calls), `FSFAST_ASYNC_SPIN_US=<µs>` (busy-wait budget of async calls,
//!   0 disables), `FSFAST_ASYNC_COMPLETION=pyo3` (no completion queue; the
//!   value is the name of the crate that used to do this).

use std::collections::HashMap;
use std::future::Future;
use std::pin::{Pin, pin};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::task::{Context, Poll, Wake, Waker};
use std::time::{Duration, Instant};

use pyo3::gc::{PyTraverseError, PyVisit};
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use tokio::runtime::{Handle, Runtime};

use crate::gate;
use crate::generations::{self, Generations};

/// How often a blocked sync call re-attaches to the interpreter to check for
/// pending signals (Ctrl-C).
pub(crate) const SIGNAL_CHECK_INTERVAL: Duration = Duration::from_millis(100);

/// The runtime together with the process that built it.
pub(crate) struct RuntimeSlot {
    pid: u32,
    rt: Runtime,
}

impl RuntimeSlot {
    /// The runtime's handle.
    pub(crate) fn handle(&self) -> &Handle {
        self.rt.handle()
    }

    /// PID of the process that built this runtime.
    pub(crate) fn pid(&self) -> u32 {
        self.pid
    }
}

/// The runtime of this process, after those inherited from its ancestors.
/// Those are never dropped (a static's value is not): their threads do not
/// exist in this process, and dropping a runtime joins them.
static RUNTIMES: Generations<RuntimeSlot> = Generations::new();

/// Incremented in every forked child, by a `pthread_atfork` child handler
/// ([`watch_forks`]) that sees each `fork()` made through the C library,
/// including forks that bypass Python's `os.register_at_fork` hooks. State
/// tied to a process's runtime (the runtime itself, backend instances, open
/// files with background work) records it and, when it changed, is rebuilt
/// or abandoned instead of touching the parent's runtime, which has no
/// threads here. Checking it is one atomic load: no `getpid` system call on
/// every operation.
static FORK_GENERATION: AtomicU64 = AtomicU64::new(0);

/// Whether the `pthread_atfork` handlers are installed. If registering them
/// failed, the Python fork hooks do their work instead.
static ATFORK_INSTALLED: AtomicBool = AtomicBool::new(false);

/// The current fork generation (see [`FORK_GENERATION`]); one atomic load.
pub(crate) fn fork_generation() -> u64 {
    FORK_GENERATION.load(Ordering::Acquire)
}

fn note_fork() {
    fsfast_core::entropy::forget_after_fork();
    FORK_GENERATION.fetch_add(1, Ordering::AcqRel);
}

/// `pthread_atfork` handler before the fork, on the forking thread.
#[cfg(unix)]
extern "C" fn on_fork_prepare() {
    generations::before_fork();
}

/// `pthread_atfork` parent handler.
#[cfg(unix)]
extern "C" fn on_fork_parent() {
    generations::after_fork();
}

/// `pthread_atfork` child handler. Runs in the child inside `fork()`, where
/// only async-signal-safe operations are allowed: a lock-free atomic
/// increment is one, and see [`generations::after_fork`].
#[cfg(unix)]
extern "C" fn on_fork_child() {
    note_fork();
    generations::after_fork();
}

/// Install the fork watcher (once per process; cheap after the first call).
/// Called before anything records a fork generation: when the module is
/// imported, before building a runtime and when creating a filesystem.
pub(crate) fn watch_forks() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        #[cfg(unix)]
        {
            // SAFETY: registers `'static` handlers. The one that runs in the
            // child between `fork()` and its return only loads and stores
            // lock-free atomics and a thread-local flag without a
            // destructor, which is async-signal-safe as required there.
            let rc = unsafe {
                libc::pthread_atfork(
                    Some(on_fork_prepare as unsafe extern "C" fn()),
                    Some(on_fork_parent as unsafe extern "C" fn()),
                    Some(on_fork_child as unsafe extern "C" fn()),
                )
            };
            if rc == 0 {
                ATFORK_INSTALLED.store(true, Ordering::Release);
            } else {
                tracing::warn!(
                    rc,
                    "fsfast: pthread_atfork failed; forks are only detected through os.fork()"
                );
            }
        }
    });
}

fn env_usize(name: &str) -> Option<usize> {
    std::env::var(name).ok()?.trim().parse().ok()
}

/// A boolean environment switch: `0`, `false`, `off` and `no` (any case)
/// turn it off; anything else, or unset, leaves it on.
fn env_switch(name: &str) -> bool {
    std::env::var(name).map_or(true, |v| {
        !matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "off" | "no"
        )
    })
}

/// Whether sync single-operation calls let backends run short blocking
/// steps inline ([`block_on_inline`]); `FSFAST_SYNC_INLINE=0` disables it
/// (a diagnostic switch, also used to measure the saving). Read once.
fn sync_inline_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| env_switch("FSFAST_SYNC_INLINE"))
}

/// Whether async calls complete through the event loop's own selector
/// ([`spawn_async`]); `FSFAST_ASYNC_COMPLETION=pyo3` uses
/// [`future_into_py`] for every pending call instead (a diagnostic
/// switch, also used to measure the saving). Read once.
#[cfg_attr(not(unix), allow(dead_code))] // no completion queue there
fn completion_queue_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("FSFAST_ASYNC_COMPLETION")
            .map_or(true, |v| !v.trim().eq_ignore_ascii_case("pyo3"))
    })
}

fn build_runtime() -> Runtime {
    watch_forks();
    let mut b = tokio::runtime::Builder::new_multi_thread();
    b.enable_all().thread_name("fsfast-rt");
    if let Some(n) = env_usize("FSFAST_WORKER_THREADS") {
        b.worker_threads(n.max(1));
    }
    if let Some(n) = env_usize("FSFAST_MAX_BLOCKING_THREADS") {
        b.max_blocking_threads(n.max(1));
    }
    // Failing to start threads leaves nothing sensible to do; PyO3 turns the
    // panic into a Python `PanicException`.
    b.build()
        .unwrap_or_else(|e| panic!("fsfast: cannot start the tokio runtime: {e}"))
}

/// The current process's runtime, building it on first use (or after a
/// fork). Cheap: two atomic loads on the fast path, plus one for every
/// runtime inherited across forks.
pub(crate) fn runtime() -> &'static RuntimeSlot {
    if let Some(slot) = RUNTIMES.get(fork_generation()) {
        return slot;
    }
    let fresh = RuntimeSlot {
        pid: std::process::id(),
        rt: build_runtime(),
    };
    // Read after `build_runtime` installed the fork watcher.
    let (slot, unused) = RUNTIMES.insert(fork_generation(), fresh);
    if let Some(ours) = unused {
        // Another thread was first.
        ours.rt.shutdown_background();
    }
    slot
}

/// `os.register_at_fork(before=...)` hook: wait, with the interpreter
/// released, until no backend code driven by fsfast runs, and keep new
/// operations from starting until the fork is done (see [`crate::gate`]).
pub(crate) fn before_fork(py: Python<'_>) {
    py.detach(gate::close_for_fork);
    if !ATFORK_INSTALLED.load(Ordering::Acquire) {
        generations::before_fork();
    }
}

/// `os.register_at_fork(after_in_parent=...)` hook: let operations resume.
pub(crate) fn after_fork_parent() {
    if !ATFORK_INSTALLED.load(Ordering::Acquire) {
        generations::after_fork();
    }
    gate::reopen_after_fork();
}

/// `os.register_at_fork(after_in_child=...)` hook: reset the fork gate. The
/// next call builds a runtime, because the fork generation has changed.
pub(crate) fn after_fork_child() {
    let child = gate::reset_in_child();
    if !ATFORK_INSTALLED.load(Ordering::Acquire) {
        if child {
            // The `pthread_atfork` handler is missing: count the fork here.
            note_fork();
        }
        generations::after_fork();
    }
}

/// Run `fut` to completion from synchronous Python code: the interpreter is
/// released while the future runs on the calling thread, and pending signals
/// are checked every [`SIGNAL_CHECK_INTERVAL`] (a signal handler raising, e.g.
/// `KeyboardInterrupt`, cancels the future and is returned as the error).
pub(crate) fn block_on<F>(py: Python<'_>, fut: F) -> PyResult<F::Output>
where
    F: Future + Send,
    F::Output: Send,
{
    let slot = runtime();
    py.detach(move || {
        let _watch = crate::watch("py.sync block_on");
        drive_with(slot, fut, false)
    })
}

/// [`block_on`] for a future that is *one* operation: while it is polled,
/// backends may run short blocking steps inline on this thread
/// (`fsfast_core::blocking`), saving a blocking-pool hand-off and a
/// cross-thread wake-up per step. Safe because this thread is not a runtime
/// worker (see [`drive_with`]) and waits for this result anyway. Not for
/// batches: their items' blocking steps would run one after another.
pub(crate) fn block_on_inline<F>(py: Python<'_>, fut: F) -> PyResult<F::Output>
where
    F: Future + Send,
    F::Output: Send,
{
    let slot = runtime();
    let inline = sync_inline_enabled();
    py.detach(move || {
        let _watch = crate::watch("py.sync block_on_inline");
        drive_with(slot, fut, inline)
    })
}

/// Drive `fut` on the current (detached) thread; backends' blocking steps
/// go to the blocking pool.
pub(crate) fn drive<F>(slot: &RuntimeSlot, fut: F) -> PyResult<F::Output>
where
    F: Future + Send,
    F::Output: Send,
{
    drive_with(slot, fut, false)
}

/// Drive `fut` on the current (detached) thread, letting backends run short
/// blocking steps inline when `inline` is set.
///
/// The future is never polled on a runtime worker thread: when called from
/// one (or from inside a poll), a helper thread drives it. So inline
/// blocking only ever occupies a thread that waits for this call.
pub(crate) fn drive_with<F>(slot: &RuntimeSlot, fut: F, inline: bool) -> PyResult<F::Output>
where
    F: Future + Send,
    F::Output: Send,
{
    if Handle::try_current().is_ok() {
        // A runtime context is active on this thread: Python code reached
        // from a finalizer running on a runtime worker (or inside a poll).
        // Blocking a worker could starve the very tasks the future waits
        // for, so drive it from a helper thread instead (rare; correctness
        // over speed). The helper works for this thread's poll, so it shares
        // its fork-gate entries (see `gate::with_inherited_depth`).
        let depth = gate::depth();
        return std::thread::scope(|s| {
            s.spawn(move || {
                gate::with_inherited_depth(depth, || run_until_complete(slot, fut, inline))
            })
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
        });
    }
    run_until_complete(slot, fut, inline)
}

/// Spin this long for a wake-up before parking the thread. Operations that
/// hand work to another thread (e.g. a backend's blocking pool) typically
/// complete within a few microseconds; catching that without a futex sleep
/// and wake-up saves a context switch per call.
const SPIN: Duration = Duration::from_micros(30);

/// Wakes the thread driving a sync call.
///
/// The thread sleeps on a mutex and condition variable that belong to this
/// one call, not with `std::thread::park`: that is not fork-safe on Apple
/// platforms. There std parks a thread on a libdispatch semaphore, which is
/// backed by a Mach semaphore once a park has had to sleep. A forked child
/// keeps the forking thread's `Thread` (and its semaphore) but not the
/// parent's Mach ports, so the child's first park that sleeps, or an unpark
/// of a sleeping thread, gets `KERN_INVALID_NAME` and libdispatch kills the
/// process with a trap (`SIGTRAP`, "Use-after-free of
/// dispatch_semaphore_t"). A call never spans a fork, so the objects here
/// were always created by the process that waits on them. (Linux parks on
/// a futex, which has no such state; this costs the same there.)
struct ThreadWaker {
    woken: AtomicBool,
    /// Set while the driving thread sleeps (or is about to) on `cvar`, so a
    /// wake-up while it is spinning costs no lock and no system call.
    sleeping: AtomicBool,
    lock: std::sync::Mutex<()>,
    cvar: std::sync::Condvar,
}

impl ThreadWaker {
    fn new() -> Self {
        ThreadWaker {
            woken: AtomicBool::new(false),
            sleeping: AtomicBool::new(false),
            lock: std::sync::Mutex::new(()),
            cvar: std::sync::Condvar::new(),
        }
    }

    /// Sleep until woken or for at most `timeout` (spurious returns are
    /// allowed: the caller re-checks `woken`).
    fn park_timeout(&self, timeout: Duration) {
        let guard = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // SeqCst pairs with `wake_by_ref`: either the waker sees `sleeping`
        // (and notifies under the lock, so not before the wait starts) or
        // this thread sees `woken` and does not wait.
        self.sleeping.store(true, Ordering::SeqCst);
        if !self.woken.load(Ordering::SeqCst) {
            drop(self.cvar.wait_timeout(guard, timeout));
        }
        self.sleeping.store(false, Ordering::Relaxed);
    }
}

impl Wake for ThreadWaker {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        // `swap` so concurrent wakes notify at most once.
        if !self.woken.swap(true, Ordering::SeqCst) && self.sleeping.load(Ordering::SeqCst) {
            drop(
                self.lock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            );
            self.cvar.notify_one();
        }
    }
}

/// A minimal executor for sync calls: polls `fut` on this thread inside the
/// runtime context (tokio's I/O and timer drivers run on its workers; the
/// blocking pool and spawned tasks are reached through the context), spins
/// briefly and then parks between wake-ups, and runs the interpreter's
/// signal handlers every [`SIGNAL_CHECK_INTERVAL`] (a handler that raises
/// cancels the call). Compared with `Runtime::block_on` this needs no timer
/// registration per call and avoids a futex round trip when the result
/// arrives quickly.
fn run_until_complete<F: Future>(slot: &RuntimeSlot, fut: F, inline: bool) -> PyResult<F::Output> {
    run_with_signal_checks(slot, fut, SIGNAL_CHECK_INTERVAL, inline, || {
        Python::attach(|py| py.check_signals())
    })
}

/// [`run_until_complete`] with the signal check and its interval as
/// parameters (tests count the checks).
///
/// With `inline`, every poll runs under
/// `fsfast_core::blocking::allow_inline(true, ..)`: backend blocking steps
/// reached from that poll run on this thread. Inline steps are short by
/// contract (long or parallel work still goes to the pool), so signal
/// checks stay timely.
///
/// The deadline is checked after every poll, not only before parking: a
/// future that is woken again within the spin window each time (a long
/// stream of quickly completing sub-operations) never parks, and must still
/// see Ctrl-C.
fn run_with_signal_checks<F: Future>(
    slot: &RuntimeSlot,
    fut: F,
    interval: Duration,
    inline: bool,
    mut check_signals: impl FnMut() -> PyResult<()>,
) -> PyResult<F::Output> {
    let _ctx = slot.rt.enter();
    let waker_state = Arc::new(ThreadWaker::new());
    let waker = Waker::from(waker_state.clone());
    let mut cx = Context::from_waker(&waker);
    let mut fut = pin!(fut);
    // Set on the first poll that does not complete, so calls finishing at
    // once never read the clock.
    let mut next_check: Option<Instant> = None;
    loop {
        // Each poll runs inside the fork gate (see `crate::gate`); this
        // thread is detached from the interpreter, so it may wait there.
        let polled = {
            let _gate = gate::enter();
            fsfast_core::blocking::allow_inline(inline, || fut.as_mut().poll(&mut cx))
        };
        if let Poll::Ready(v) = polled {
            return Ok(v);
        }
        let now = Instant::now();
        let deadline = *next_check.get_or_insert(now + interval);
        if now >= deadline {
            check_signals()?;
            next_check = Some(now + interval);
        }
        let spin_until = now + SPIN;
        while !waker_state.woken.swap(false, Ordering::Acquire) {
            let now = Instant::now();
            if now < spin_until {
                std::hint::spin_loop();
                continue;
            }
            let deadline = next_check.unwrap_or(now);
            if now >= deadline {
                // Re-poll after every interval as well: a spurious poll is
                // harmless, and a lost wake-up cannot hang the call. The
                // signal check runs at the top of the loop.
                break;
            }
            waker_state.park_timeout(deadline - now);
        }
    }
}

// ---------------------------------------------------------------------------
// Async calls: completion through the event loop's own selector.
//
// The usual bridge ([`future_into_py`], which every loop supports) resolves an
// asyncio future in three hops after the Rust future is ready: a tokio worker
// polls it, a blocking-pool thread takes the interpreter to convert the
// result, and `call_soon_threadsafe` wakes the event loop. With a backend that
// itself waits on the blocking pool (local files) that is ~150 µs per call.
// Here, instead:
//
// * The operation is polled once on the calling (event-loop) thread with a
//   real waker. Ready at once (memory, caches): an already-resolved future
//   is returned.
// * Pending only on a short blocking step (`fsfast_core::blocking`: a local
//   `stat`, a small read or write) while the loop has nothing else ready to
//   run: the calling thread busy-waits for that step (detached from the
//   interpreter) for at most [`async_spin`], polls again and usually returns
//   an already-resolved future. The loop would otherwise go to sleep in its
//   selector and pay a full thread wake-up (plus a loop iteration) for the
//   result. Not while other callbacks are ready or while a result resolved
//   this way is still held unconsumed (a batch being launched): those calls
//   must overlap instead. See [`Task::first_polls`] and
//   [`Completer::spin_budget`].
// * Otherwise the waker belongs to a [`Task`]: waking it pushes the task on
//   its loop's [`Completer`] queue and signals an eventfd (a pipe on other
//   Unixes) that the loop watches with `add_reader`. No thread hop, no
//   interpreter needed on the waking thread.
// * The loop thread drains the queue in one callback ([`CompletionReader`]),
//   batching every completion that arrived since the last wake-up. A woken
//   task is polled once more right there (detached from the interpreter):
//   one blocking step (a `stat`, a small read) is then complete and the
//   asyncio future is resolved directly, on its own thread.
// * A task still pending after that poll is long-running (network I/O,
//   several steps): it moves to a tokio task, so the loop thread never
//   drives I/O, and its result comes back through the same queue.
//
// Cancelling the asyncio future drops the Rust future (or aborts its tokio
// task). Loops without `add_reader` (Windows' proactor loop) fall back to
// [`future_into_py`]. A closed or collected loop drops every pending one
// ([`Completer::shut_down`]).
// ---------------------------------------------------------------------------

/// The future of an async operation, with its result converted to Python
/// on the event-loop thread.
pub(crate) type OpFuture = Pin<Box<dyn Future<Output = crate::out::Converted> + Send>>;

/// The running event loop of this thread (`RuntimeError` without one).
fn running_loop(py: Python<'_>) -> PyResult<Bound<'_, PyAny>> {
    static GET_RUNNING_LOOP: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
    GET_RUNNING_LOOP
        .import(py, "asyncio", "get_running_loop")?
        .call0()
}

/// Return an asyncio awaitable for `fut`, bound to the running event loop
/// (`RuntimeError` without one, before anything is polled).
///
/// The future is first polled on the calling thread with the interpreter
/// released; if that completes it, the result is returned as an
/// already-resolved asyncio future.
pub(crate) fn spawn_async<'py>(py: Python<'py>, fut: OpFuture) -> PyResult<Bound<'py, PyAny>> {
    let event_loop = running_loop(py)?;
    let slot = runtime();
    let completer = completer_for(py, &event_loop)?;
    if completer.notify.is_none() {
        return spawn_async_fallback(py, event_loop, slot, completer, fut);
    }
    let spin = completer.spin_budget(py);
    let task = Arc::new(Task {
        fut: parking_lot::Mutex::new(Stage::Loop(fut)),
        id: std::sync::OnceLock::new(),
        completer,
        scheduled: AtomicBool::new(false),
        spin: std::sync::atomic::AtomicU8::new(SPIN_ARMED),
    });
    let (polled, spun) = py.detach(|| task.first_polls(slot, spin));
    match polled {
        Polled::Ready(out) => {
            let fut = resolved_future(py, &event_loop, outcome_into_py(py, out))?;
            if spun {
                task.completer.note_spun(&fut);
            }
            Ok(fut)
        }
        Polled::Pending => {
            // Wakes that already happened are queued and only processed by
            // the loop, i.e. after this returns and the future is set.
            let py_future = event_loop.call_method0(pyo3::intern!(py, "create_future"))?;
            let id = task.completer.register(Pending {
                future: py_future.clone().unbind(),
                handover: None,
                op: Some(Op::Loop(task.clone())),
            });
            let _ = task.id.set(id);
            let on_done = Bound::new(py, CancelOnDone(task))?;
            py_future.call_method1(pyo3::intern!(py, "add_done_callback"), (on_done,))?;
            Ok(py_future)
        }
        Polled::Gone => unreachable!("a new task holds its future"),
    }
}

/// `spawn_async` for loops without `add_reader`: first poll here (no-op
/// waker), then [`future_into_py`].
fn spawn_async_fallback<'py>(
    py: Python<'py>,
    event_loop: Bound<'py, PyAny>,
    slot: &RuntimeSlot,
    completer: Arc<Completer>,
    mut fut: OpFuture,
) -> PyResult<Bound<'py, PyAny>> {
    let first = py.detach(|| {
        let _ctx = slot.handle().enter();
        poll_op(&mut fut, &mut Context::from_waker(Waker::noop()))
    });
    match first {
        Poll::Ready(out) => resolved_future(py, &event_loop, outcome_into_py(py, out)),
        Poll::Pending => future_into_py(py, &event_loop, slot, completer, fut),
    }
}

pyo3::create_exception!(
    fsfast._core,
    RustPanic,
    pyo3::exceptions::PyException,
    "A Rust future panicked; raised where its result is awaited."
);

/// Wrap `fut` in an asyncio future of `event_loop` (the running loop, looked
/// up by the caller), using nothing of the loop but `call_soon_threadsafe`.
///
/// `fut` runs as a tokio task. Its result is converted to Python on a
/// blocking-pool thread, because a runtime worker must not wait for the
/// interpreter, and handed over in a callback on the loop's thread, which
/// runs in the caller's context (`contextvars`). Cancelling the asyncio
/// future drops `fut`.
fn future_into_py<'py>(
    py: Python<'py>,
    event_loop: &Bound<'py, PyAny>,
    slot: &RuntimeSlot,
    completer: Arc<Completer>,
    mut fut: OpFuture,
) -> PyResult<Bound<'py, PyAny>> {
    static COPY_CONTEXT: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
    let context = COPY_CONTEXT
        .import(py, "contextvars", "copy_context")?
        .call0()?;
    let py_future = event_loop.call_method0(pyo3::intern!(py, "create_future"))?;
    // Listed before the task exists, so that it finds its entry.
    let id = completer.register(Pending {
        future: py_future.clone().unbind(),
        handover: Some(Handover {
            event_loop: event_loop.clone().unbind(),
            context: context.unbind(),
        }),
        op: None,
    });
    let listed = completer.clone();
    let task = slot.handle().spawn(async move {
        // Only `fut` runs inside the fork gate: the handover attaches to the
        // interpreter, which must never happen while holding a gate entry
        // (the forking thread waits for gate entries and then needs the
        // interpreter back).
        let out = std::future::poll_fn(|cx| poll_op(&mut fut, cx)).await;
        // Whatever it still holds is released before the caller goes on.
        drop(fut);
        tokio::task::spawn_blocking(move || {
            // Not at the end of the process, when the interpreter is gone or
            // going: nobody is left to be told.
            Python::try_attach(|py| {
                // Gone: cancelled, or the loop is.
                if let Some(pending) = listed.take(id) {
                    pending.hand_over(py, out);
                }
            });
        });
    });
    completer.set_op(id, Op::Tokio(task.abort_handle()));
    let on_done = Bound::new(py, AbortOnCancel(completer, id))?;
    py_future.call_method1(pyo3::intern!(py, "add_done_callback"), (on_done,))?;
    Ok(py_future)
}

/// What [`future_into_py`] needs to bring a result to its asyncio future.
struct Handover {
    event_loop: Py<PyAny>,
    context: Py<PyAny>,
}

impl Pending {
    /// Convert the task's result (or the panic that ended it) and have the
    /// loop's thread resolve the asyncio future with it.
    fn hand_over(self, py: Python<'_>, out: Outcome) {
        let Some(handover) = self.handover else {
            return;
        };
        let handed = || -> PyResult<()> {
            if is_done(self.future.bind(py))? {
                return Ok(()); // cancelled: spare the conversion
            }
            let result = outcome_into_py(py, out);
            let resolve = Resolve {
                py_future: self.future.clone_ref(py),
                result: result.map(Bound::unbind),
            };
            let kwargs = pyo3::types::PyDict::new(py);
            kwargs.set_item(pyo3::intern!(py, "context"), &handover.context)?;
            handover.event_loop.bind(py).call_method(
                pyo3::intern!(py, "call_soon_threadsafe"),
                (resolve,),
                Some(&kwargs),
            )?;
            Ok(())
        };
        if let Err(e) = handed() {
            // The loop was closed meanwhile. The awaiting code will never
            // run again, so all that can be done is to say so on stderr.
            e.print_and_set_sys_last_vars(py);
        }
    }
}

fn is_done(py_future: &Bound<'_, PyAny>) -> PyResult<bool> {
    py_future
        .call_method0(pyo3::intern!(py_future.py(), "done"))?
        .is_truthy()
}

/// The text of a panic, if it has one.
fn panic_message(panic: &(dyn std::any::Any + Send)) -> &str {
    if let Some(s) = panic.downcast_ref::<&str>() {
        s
    } else if let Some(s) = panic.downcast_ref::<String>() {
        s
    } else {
        "unknown error"
    }
}

/// `call_soon_threadsafe` callback: resolves the asyncio future, on the
/// loop's thread, unless it was cancelled meanwhile.
#[pyclass(frozen)]
struct Resolve {
    py_future: Py<PyAny>,
    result: PyResult<Py<PyAny>>,
}

#[pymethods]
impl Resolve {
    fn __call__(&self, py: Python<'_>) -> PyResult<()> {
        let fut = self.py_future.bind(py);
        if is_done(fut)? {
            return Ok(());
        }
        let result = match &self.result {
            Ok(v) => Ok(v.bind(py).clone()),
            Err(e) => Err(e.clone_ref(py)),
        };
        set_outcome(py, fut, result)
    }

    /// The queued callback is the loop's: see [`Completer::shut_down`].
    fn __traverse__(&self, visit: PyVisit<'_>) -> Result<(), PyTraverseError> {
        visit.call(&self.py_future)
    }
}

/// `add_done_callback` hook of [`future_into_py`]: a cancelled asyncio future
/// ends the tokio task, which drops the Rust future.
#[pyclass(frozen)]
struct AbortOnCancel(Arc<Completer>, u64);

#[pymethods]
impl AbortOnCancel {
    fn __call__(&self, fut: &Bound<'_, PyAny>) -> PyResult<()> {
        if fut
            .call_method0(pyo3::intern!(fut.py(), "cancelled"))?
            .is_truthy()?
        {
            // The entry's future is this one, still referenced by `fut`.
            if let Some(Pending {
                op: Some(Op::Tokio(task)),
                ..
            }) = self.0.take(self.1)
            {
                task.abort();
            }
        }
        Ok(())
    }
}

/// An asyncio future of `event_loop` already holding `result` (or its
/// exception), so awaiting it returns or raises immediately.
fn resolved_future<'py>(
    py: Python<'py>,
    event_loop: &Bound<'py, PyAny>,
    result: PyResult<Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyAny>> {
    let fut = event_loop.call_method0(pyo3::intern!(py, "create_future"))?;
    set_outcome(py, &fut, result)?;
    Ok(fut)
}

fn set_outcome<'py>(
    py: Python<'py>,
    fut: &Bound<'py, PyAny>,
    result: PyResult<Bound<'py, PyAny>>,
) -> PyResult<()> {
    match result {
        Ok(v) => fut.call_method1(pyo3::intern!(py, "set_result"), (v,))?,
        Err(e) => fut.call_method1(pyo3::intern!(py, "set_exception"), (e.into_value(py),))?,
    };
    Ok(())
}

/// What became of an operation: its result, or the panic that ended it.
type Outcome = std::thread::Result<crate::out::Converted>;

/// Poll `fut` inside the fork gate. A panic is an outcome like any other,
/// because the code awaiting the operation would otherwise wait for ever;
/// `fut` must not be polled again after it.
fn poll_op(fut: &mut OpFuture, cx: &mut Context<'_>) -> Poll<Outcome> {
    let poll = || {
        let _gate = gate::enter();
        fut.as_mut().poll(cx)
    };
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(poll)) {
        Ok(polled) => polled.map(Ok),
        Err(panic) => Poll::Ready(Err(panic)),
    }
}

/// The Python result of an operation, or the exception to raise.
fn outcome_into_py(py: Python<'_>, out: Outcome) -> PyResult<Bound<'_, PyAny>> {
    match out {
        Ok(out) => out.into_pyobject(py),
        Err(panic) => Err(RustPanic::new_err(format!(
            "rust future panicked: {}",
            panic_message(&*panic)
        ))),
    }
}

/// Where a task's future is.
enum Stage {
    /// Polled on the event-loop thread (first and second poll).
    Loop(OpFuture),
    /// Moved to a tokio task (still pending after the second poll).
    Spawned(tokio::task::AbortHandle),
    /// Completed, or dropped because the asyncio future was cancelled.
    Gone,
}

enum Polled {
    Ready(Outcome),
    Pending,
    Gone,
}

/// [`Task::spin`]: the calling thread is not (or no longer) waiting for a
/// wake-up; wakes go through the completion queue.
const SPIN_OFF: u8 = 0;
/// The calling thread polls or busy-waits for the task: a wake only sets
/// [`SPIN_WOKEN`].
const SPIN_ARMED: u8 = 1;
/// Woken while [`SPIN_ARMED`]: the calling thread polls again.
const SPIN_WOKEN: u8 = 2;

/// Default for [`async_spin`], in microseconds: comfortably above one
/// blocking-pool round trip plus a small local syscall on a loaded VM
/// (about 15-30 µs here), far below anything a network operation takes.
const DEFAULT_ASYNC_SPIN_US: u64 = 50;

/// How long an async call may busy-wait on the event-loop thread for a
/// short blocking step before handing over to the completion queue
/// (`FSFAST_ASYNC_SPIN_US`, default [`DEFAULT_ASYNC_SPIN_US`]; 0 disables
/// spinning). Read once per process.
fn async_spin() -> Duration {
    static SPIN_US: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    Duration::from_micros(*SPIN_US.get_or_init(|| {
        env_usize("FSFAST_ASYNC_SPIN_US").map_or(DEFAULT_ASYNC_SPIN_US, |v| v as u64)
    }))
}

/// One awaited operation.
struct Task {
    fut: parking_lot::Mutex<Stage>,
    /// Its entry in [`Completer::pending`] (set right after the first poll).
    id: std::sync::OnceLock<u64>,
    completer: Arc<Completer>,
    /// Queued for a poll on the loop thread (coalesces repeated wakes).
    scheduled: AtomicBool,
    /// Hand-off with the calling thread during the first polls
    /// ([`SPIN_OFF`], [`SPIN_ARMED`], [`SPIN_WOKEN`]).
    spin: std::sync::atomic::AtomicU8,
}

impl Wake for Task {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        // The calling thread is still polling or waiting for this task:
        // flag it, no queue, no eventfd. (Already woken: nothing to add.)
        match self.spin.compare_exchange(
            SPIN_ARMED,
            SPIN_WOKEN,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) | Err(SPIN_WOKEN) => return,
            Err(_) => {}
        }
        self.schedule();
    }
}

impl Task {
    /// Queue a poll on the loop thread (once until that poll starts).
    fn schedule(self: &Arc<Self>) {
        if !self.scheduled.swap(true, Ordering::AcqRel) {
            self.completer.push(Completion::Poll(self.clone()));
        }
    }

    /// The first poll(s), on the calling (event-loop) thread, detached from
    /// the interpreter. `spin` is the busy-wait budget, `None` when the
    /// loop has other work ready.
    ///
    /// After a `Pending` poll the thread busy-waits for the task's wake-up
    /// only if that poll sent a short blocking step to the pool
    /// (`fsfast_core::blocking::pool_dispatches` moved): such a step takes
    /// microseconds, while a sleeping event loop pays a full thread wake-up
    /// (eventfd, selector, one more loop iteration) for the result. The
    /// wait is bounded by `spin` in total, so the loop is never held longer
    /// than that, whatever the backend does; network I/O and timers never
    /// trigger it. On return the task is [`SPIN_OFF`] and any later (or
    /// unconsumed) wake goes through the completion queue.
    ///
    /// Also returns whether the result came after a busy-wait.
    fn first_polls(self: &Arc<Self>, slot: &RuntimeSlot, spin: Option<Duration>) -> (Polled, bool) {
        let mut deadline: Option<Instant> = None;
        loop {
            let before = fsfast_core::blocking::pool_dispatches();
            let polled = self.poll_on_this_thread(slot);
            if !matches!(polled, Polled::Pending) {
                self.spin.store(SPIN_OFF, Ordering::Release);
                return (polled, deadline.is_some());
            }
            let short_step = fsfast_core::blocking::pool_dispatches() != before;
            let mut may_spin = false;
            if let (Some(budget), true) = (spin, short_step) {
                let now = Instant::now();
                let end = *deadline.get_or_insert(now + budget);
                may_spin = now < end;
                while may_spin && self.spin.load(Ordering::Acquire) != SPIN_WOKEN {
                    std::hint::spin_loop();
                    may_spin = Instant::now() < end;
                }
            }
            match self.spin.compare_exchange(
                SPIN_ARMED,
                SPIN_OFF,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                // Not woken: the queue delivers the wake-up later.
                Ok(_) => return (Polled::Pending, false),
                // Woken in time: re-arm and poll again right here.
                Err(_) if may_spin => self.spin.store(SPIN_ARMED, Ordering::Release),
                // Woken, but no (more) spinning: let the loop poll it.
                Err(_) => {
                    self.spin.store(SPIN_OFF, Ordering::Release);
                    self.schedule();
                    return (Polled::Pending, false);
                }
            }
        }
    }

    /// Poll the future on this (detached, non-worker) thread with the task
    /// as waker. Inline blocking is not allowed here: this is the event
    /// loop's thread, which must not wait for syscalls.
    fn poll_on_this_thread(self: &Arc<Self>, slot: &RuntimeSlot) -> Polled {
        let mut stage = self.fut.lock();
        let Stage::Loop(fut) = &mut *stage else {
            return Polled::Gone; // a stale wake-up
        };
        let waker = Waker::from(self.clone());
        let polled = {
            let _ctx = slot.handle().enter();
            poll_op(fut, &mut Context::from_waker(&waker))
        };
        match polled {
            Poll::Ready(out) => {
                *stage = Stage::Gone;
                Polled::Ready(out)
            }
            Poll::Pending => Polled::Pending,
        }
    }

    /// Second poll, on the loop thread (from the completion callback).
    /// Still pending: continue on a tokio task.
    fn poll_or_spawn(self: &Arc<Self>, slot: &RuntimeSlot) -> Option<Outcome> {
        match self.poll_on_this_thread(slot) {
            Polled::Ready(out) => Some(out),
            Polled::Gone => None,
            Polled::Pending => {
                let mut stage = self.fut.lock();
                if let Stage::Loop(_) = &*stage {
                    let Stage::Loop(mut fut) = std::mem::replace(&mut *stage, Stage::Gone) else {
                        unreachable!()
                    };
                    let task = self.clone();
                    let handle = slot.handle().spawn(async move {
                        // Every poll inside the fork gate (as `gate::Gated`,
                        // without boxing the boxed future again).
                        let out = std::future::poll_fn(|cx| poll_op(&mut fut, cx)).await;
                        // Tier C: park a finished async call before its
                        // result is handed to the loop (C3).
                        crate::failpoint("py.async.done");
                        let completer = task.completer.clone();
                        completer.push(Completion::Done(task, out));
                    });
                    *stage = Stage::Spawned(handle.abort_handle());
                }
                None
            }
        }
    }

    /// Resolve the asyncio future with `out` (on the loop thread), unless
    /// it was cancelled meanwhile.
    fn resolve(&self, py: Python<'_>, out: Outcome) -> PyResult<()> {
        let Some(&id) = self.id.get() else {
            return Ok(());
        };
        let pending = self.completer.take(id);
        let fut = pending.as_ref().map(|p| p.future.bind(py));
        let Some(fut) = fut.filter(|fut| !matches!(is_done(fut), Ok(true))) else {
            // The caller was told "cancelled" and `out` is dropped here,
            // whatever it holds (C3). Count-only: the loop thread is
            // attached.
            crate::failpoint("py.async.resolve.discarded");
            return Ok(());
        };
        set_outcome(py, fut, outcome_into_py(py, out))
    }

    /// The asyncio future was cancelled: drop the Rust future (cancelling
    /// the operation) or abort the tokio task driving it.
    fn cancel(&self, py: Python<'_>) {
        // Count-only (attached).
        crate::failpoint("py.async.cancel");
        if let Some(&id) = self.id.get() {
            drop(self.completer.take(id));
        }
        let stage = std::mem::replace(&mut *self.fut.lock(), Stage::Gone);
        match stage {
            Stage::Loop(fut) => {
                // Drop handlers may wait (locks) or need the runtime context.
                let slot = runtime();
                py.detach(move || {
                    let _gate = gate::enter();
                    let _ctx = slot.handle().enter();
                    drop(fut);
                });
            }
            Stage::Spawned(abort) => abort.abort(),
            Stage::Gone => {}
        }
    }

    /// Drop the operation of an abandoned loop. Never waits and never calls
    /// Python: this runs while the loop closes or the collector works, so a
    /// future still held here is dropped on a runtime worker.
    fn abandon(&self) {
        let stage = std::mem::replace(&mut *self.fut.lock(), Stage::Gone);
        match stage {
            Stage::Loop(fut) => {
                runtime().handle().spawn(async move {
                    let _gate = gate::enter();
                    drop(fut);
                });
            }
            Stage::Spawned(abort) => abort.abort(),
            Stage::Gone => {}
        }
    }
}

/// `add_done_callback` hook: cancels the Rust side when the asyncio future
/// is cancelled.
#[pyclass(frozen)]
struct CancelOnDone(Arc<Task>);

#[pymethods]
impl CancelOnDone {
    fn __call__(&self, py: Python<'_>, fut: &Bound<'_, PyAny>) -> PyResult<()> {
        if fut
            .call_method0(pyo3::intern!(py, "cancelled"))?
            .is_truthy()?
        {
            self.0.cancel(py);
        }
        Ok(())
    }
}

/// Work for the event-loop thread.
enum Completion {
    /// The task was woken: poll it again.
    Poll(Arc<Task>),
    /// The task's tokio side finished: resolve its asyncio future.
    Done(Arc<Task>, Outcome),
}

/// A pending call, as its loop's [`Completer`] lists it.
struct Pending {
    /// The asyncio future awaiting it.
    future: Py<PyAny>,
    /// Set by [`future_into_py`] only.
    handover: Option<Handover>,
    /// How to end it (`None` only until its task is spawned).
    op: Option<Op>,
}

/// What runs a pending call.
enum Op {
    Loop(Arc<Task>),
    Tokio(tokio::task::AbortHandle),
}

impl Op {
    fn abandon(self) {
        match self {
            Op::Loop(task) => task.abandon(),
            Op::Tokio(task) => task.abort(),
        }
    }
}

/// The pending calls of one loop. Changed and read with the interpreter
/// attached only, and no Python code runs while it is locked.
#[derive(Default)]
struct PendingCalls {
    next: u64,
    calls: HashMap<u64, Pending>,
}

/// How a [`Completer`] finds its loop again, without keeping it alive.
enum LoopRef {
    Weak(Py<pyo3::types::PyWeakrefReference>),
    /// A loop without weak references is never collected while it is listed.
    Strong(Py<PyAny>),
}

impl LoopRef {
    fn new(event_loop: &Bound<'_, PyAny>) -> Self {
        match pyo3::types::PyWeakrefReference::new(event_loop) {
            Ok(weak) => LoopRef::Weak(weak.unbind()),
            Err(_) => LoopRef::Strong(event_loop.clone().unbind()),
        }
    }

    fn get<'py>(&self, py: Python<'py>) -> Option<Bound<'py, PyAny>> {
        use pyo3::types::PyWeakrefMethods;
        match self {
            LoopRef::Weak(weak) => weak.bind(py).upgrade(),
            LoopRef::Strong(event_loop) => Some(event_loop.bind(py).clone()),
        }
    }
}

/// What fsfast keeps for one event loop: its pending calls and, where the
/// loop watches descriptors, the completion queue with the descriptor the
/// loop watches (`add_reader`) to learn that the queue is not empty.
struct Completer {
    event_loop: LoopRef,
    pending: parking_lot::Mutex<PendingCalls>,
    /// Set once by [`Completer::shut_down`], under the queue's lock.
    shut: AtomicBool,
    queue: parking_lot::Mutex<Vec<Completion>>,
    /// The loop's queue of ready callbacks (`BaseEventLoop._ready`, a
    /// deque), if it has one: async calls only busy-wait while it is empty
    /// (see [`Task::first_polls`]). `None` (e.g. uvloop): never spin.
    ready: Option<Py<PyAny>>,
    /// The last asyncio future resolved after a busy-wait, weakly. While
    /// it is alive the caller holds results it has not consumed, i.e. it is
    /// launching a batch of calls before awaiting them (`gather` over
    /// awaitables created up front): those must overlap, so nothing spins
    /// until it is gone. Only touched with the interpreter attached.
    last_spun: parking_lot::Mutex<Option<Py<pyo3::types::PyWeakrefReference>>>,
    /// Whether the descriptor has been signalled since the loop last
    /// drained the queue: one `write` per batch of completions.
    signaled: AtomicBool,
    /// `None`: results arrive through [`future_into_py`].
    notify: Option<Notifier>,
    /// Fork generation that created it (the descriptor is shared with the
    /// parent after a fork).
    generation: u64,
}

impl Completer {
    /// The busy-wait budget for an async call made now: `None` when spinning
    /// is disabled, the loop's ready queue is unknown, or other callbacks
    /// are ready to run (e.g. the other tasks of an `asyncio.gather`, which
    /// would otherwise run one after another instead of overlapping).
    fn spin_budget(&self, py: Python<'_>) -> Option<Duration> {
        let budget = async_spin();
        if budget.is_zero() {
            return None;
        }
        let ready = self.ready.as_ref()?.bind(py);
        if !matches!(ready.len(), Ok(0)) {
            return None;
        }
        let mut last = self.last_spun.lock();
        if let Some(w) = &*last {
            use pyo3::types::PyWeakrefMethods;
            if w.bind(py).upgrade().is_some() {
                return None;
            }
            *last = None;
        }
        Some(budget)
    }

    /// Remember `fut`, just resolved after a busy-wait (see `last_spun`).
    fn note_spun(&self, fut: &Bound<'_, PyAny>) {
        // asyncio futures (C and Python) support weak references; if one
        // does not, the batch detection is simply off for it.
        *self.last_spun.lock() = pyo3::types::PyWeakrefReference::new(fut)
            .ok()
            .map(Bound::unbind);
    }

    fn register(&self, pending: Pending) -> u64 {
        let mut list = self.pending.lock();
        let id = list.next;
        list.next += 1;
        list.calls.insert(id, pending);
        id
    }

    fn set_op(&self, id: u64, op: Op) {
        if let Some(pending) = self.pending.lock().calls.get_mut(&id) {
            pending.op = Some(op);
        }
    }

    fn take(&self, id: u64) -> Option<Pending> {
        self.pending.lock().calls.remove(&id)
    }

    /// The loop will deliver nothing any more: drop every pending call, so
    /// that what it holds (concurrency permits above all) is free again.
    /// Returns their entries, for the caller to release. Does nothing in a
    /// forked child to what the parent left: the loop, its descriptor and
    /// its calls are the parent's.
    fn shut_down(&self) -> Vec<Pending> {
        if self.generation != fork_generation() {
            return Vec::new();
        }
        let queued = {
            let mut queue = self.queue.lock();
            self.shut.store(true, Ordering::Release);
            std::mem::take(&mut *queue)
        };
        // Also breaks the task <-> completer reference cycle.
        drop(queued);
        let mut calls: Vec<Pending> = {
            let mut list = self.pending.lock();
            list.calls.drain().map(|(_, pending)| pending).collect()
        };
        for pending in &mut calls {
            if let Some(op) = pending.op.take() {
                op.abandon();
            }
        }
        calls
    }

    /// [`Completer::shut_down`], and if the loop is in fact still open (it
    /// dropped its reader or timer for another reason), cancel the awaiting
    /// futures, which would otherwise wait for ever.
    fn shut_down_and_tell(&self, py: Python<'_>) {
        let calls = self.shut_down();
        if calls.is_empty() {
            return;
        }
        // This may run while an exception is propagating.
        let raised = PyErr::take(py);
        let open = self.event_loop.get(py).filter(|event_loop| {
            let closed = event_loop.call_method0(pyo3::intern!(py, "is_closed"));
            matches!(closed.and_then(|v| v.is_truthy()), Ok(false))
        });
        if let Some(event_loop) = open {
            for pending in &calls {
                let told = pending
                    .future
                    .bind(py)
                    .getattr(pyo3::intern!(py, "cancel"))
                    .and_then(|cancel| {
                        event_loop
                            .call_method1(pyo3::intern!(py, "call_soon_threadsafe"), (cancel,))
                    });
                if let Err(e) = told {
                    e.write_unraisable(py, Some(&event_loop));
                }
            }
        }
        if let Some(e) = raised {
            e.restore(py);
        }
    }

    fn push(&self, c: Completion) {
        let mut queue = self.queue.lock();
        if self.shut.load(Ordering::Acquire) {
            return;
        }
        queue.push(c);
        drop(queue);
        // AcqRel RMW on both sides (see `CompletionReader::__call__`): if
        // this sees `true`, the loop's later swap to `false` synchronises
        // with it and its drain sees the item just pushed.
        if !self.signaled.swap(true, Ordering::AcqRel)
            && let Some(notify) = &self.notify
        {
            notify.signal();
        }
    }
}

/// What the loop holds for fsfast, and drops when it is closed: its
/// `add_reader` callback, which drains the queue on the loop thread, or,
/// without one, a timer that never comes due. Dropping it ends the loop's
/// pending calls. It alone shows their futures to the garbage collector.
#[pyclass(frozen)]
struct CompletionReader {
    completer: Arc<Completer>,
    /// Whether the loop took it. Otherwise dropping it means nothing.
    held: AtomicBool,
}

#[pymethods]
impl CompletionReader {
    fn __call__(slf: &Bound<'_, Self>) -> PyResult<()> {
        let py = slf.py();
        let completer = &slf.get().completer;
        let Some(notify) = &completer.notify else {
            // A loop with a virtual clock reached the timer: set it again.
            if let Some(event_loop) = completer.event_loop.get(py) {
                call_never(&event_loop, slf)?;
            }
            return Ok(());
        };
        notify.drain();
        completer.signaled.swap(false, Ordering::AcqRel);
        let items = std::mem::take(&mut *completer.queue.lock());
        if items.is_empty() {
            return Ok(());
        }
        let slot = runtime();
        let mut first_err = None;
        for item in items {
            let r = match item {
                Completion::Poll(task) => {
                    task.scheduled.store(false, Ordering::Release);
                    match py.detach(|| task.poll_or_spawn(slot)) {
                        Some(out) => task.resolve(py, out),
                        None => Ok(()),
                    }
                }
                Completion::Done(task, out) => task.resolve(py, out),
            };
            // Keep resolving the others; report the first failure to the
            // loop's exception handler.
            if let Err(e) = r {
                first_err.get_or_insert(e);
            }
        }
        first_err.map_or(Ok(()), Err)
    }

    fn __traverse__(&self, visit: PyVisit<'_>) -> Result<(), PyTraverseError> {
        let completer = &self.completer;
        if completer.generation != fork_generation() {
            return Ok(());
        }
        if let Some(ready) = &completer.ready {
            visit.call(ready)?;
        }
        // Not listed now: the collector takes what it is not shown as
        // referenced from outside, which only postpones a collection.
        if let Some(list) = completer.pending.try_lock() {
            for pending in list.calls.values() {
                visit.call(&pending.future)?;
                if let Some(handover) = &pending.handover {
                    visit.call(&handover.event_loop)?;
                    visit.call(&handover.context)?;
                }
            }
        }
        Ok(())
    }

    /// The loop is garbage, and so is this.
    fn __clear__(&self) {
        drop(self.completer.shut_down());
    }
}

impl Drop for CompletionReader {
    fn drop(&mut self) {
        if self.completer.generation != fork_generation() {
            // Never dropped in the child: see `completer_for`.
            std::mem::forget(self.completer.clone());
        } else if *self.held.get_mut()
            && Python::try_attach(|py| self.completer.shut_down_and_tell(py)).is_none()
        {
            drop(self.completer.shut_down());
        }
    }
}

/// Have `event_loop` hold `reader` until it is closed, with a timer: closing
/// a loop drops its timers.
fn call_never(event_loop: &Bound<'_, PyAny>, reader: &Bound<'_, CompletionReader>) -> PyResult<()> {
    /// About three years, within what every loop accepts.
    const NEVER_SECS: f64 = 1e8;
    let py = event_loop.py();
    event_loop.call_method1(pyo3::intern!(py, "call_later"), (NEVER_SECS, reader))?;
    Ok(())
}

/// A non-blocking, close-on-exec descriptor pair to wake the event loop.
#[cfg(unix)]
struct Notifier {
    read_fd: std::os::fd::OwnedFd,
    /// `None` for an eventfd (read and write on the same descriptor).
    write_fd: Option<std::os::fd::OwnedFd>,
}

#[cfg(unix)]
impl Notifier {
    fn new() -> std::io::Result<Self> {
        use std::os::fd::FromRawFd;
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            // SAFETY: plain syscall; the result is checked before use.
            let fd = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
            if fd < 0 {
                return Err(std::io::Error::last_os_error());
            }
            // SAFETY: `fd` is a new descriptor owned by nothing else.
            let read_fd = unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) };
            Ok(Notifier {
                read_fd,
                write_fd: None,
            })
        }
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        {
            let mut fds = [0 as libc::c_int; 2];
            // SAFETY: `fds` has room for the two descriptors `pipe` writes.
            if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
                return Err(std::io::Error::last_os_error());
            }
            // SAFETY: both descriptors are new and owned by nothing else.
            let (r, w) = unsafe {
                (
                    std::os::fd::OwnedFd::from_raw_fd(fds[0]),
                    std::os::fd::OwnedFd::from_raw_fd(fds[1]),
                )
            };
            for fd in [fds[0], fds[1]] {
                // SAFETY: fcntl on descriptors owned above.
                unsafe {
                    let fl = libc::fcntl(fd, libc::F_GETFL);
                    libc::fcntl(fd, libc::F_SETFL, fl | libc::O_NONBLOCK);
                    libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
                }
            }
            Ok(Notifier {
                read_fd: r,
                write_fd: Some(w),
            })
        }
    }

    fn raw_read_fd(&self) -> i32 {
        use std::os::fd::AsRawFd;
        self.read_fd.as_raw_fd()
    }

    /// Make the descriptor readable (from any thread).
    fn signal(&self) {
        use std::os::fd::AsRawFd;
        let fd = self.write_fd.as_ref().unwrap_or(&self.read_fd).as_raw_fd();
        let one: u64 = 1;
        // An eventfd takes an 8-byte counter increment; for a pipe any byte
        // will do (the first of `one`). EAGAIN (pipe full, counter at max)
        // means it is readable already.
        let len = if self.write_fd.is_some() { 1 } else { 8 };
        // SAFETY: writes `len <= 8` bytes from a live local `u64`.
        let _ = unsafe { libc::write(fd, (&raw const one).cast(), len) };
    }

    /// Consume the readiness (on the loop thread).
    fn drain(&self) {
        let mut buf = [0u8; 64];
        loop {
            // SAFETY: reads at most `buf.len()` bytes into a live buffer.
            let n = unsafe { libc::read(self.raw_read_fd(), buf.as_mut_ptr().cast(), buf.len()) };
            // An eventfd is reset by one read; a pipe is read until empty.
            if n <= 0 || self.write_fd.is_none() {
                break;
            }
        }
    }
}

/// Never constructed off Unix ([`register_completer`] makes no notifier).
#[cfg(not(unix))]
struct Notifier;

#[cfg(not(unix))]
impl Notifier {
    fn signal(&self) {}
    fn drain(&self) {}
}

thread_local! {
    /// The completers of the event loops this thread ran async calls on;
    /// normally one. They refer to their loops weakly. Entries are pruned
    /// when their loop is closed or gone.
    static LOOPS: std::cell::RefCell<Vec<Arc<Completer>>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// The completer of `event_loop` (the running loop of this thread), creating
/// and registering one on first use.
///
/// A loop keeps its completer while it is open, even when the thread runs
/// another loop meanwhile: futures pending on it still complete when it
/// runs again.
fn completer_for(py: Python<'_>, event_loop: &Bound<'_, PyAny>) -> PyResult<Arc<Completer>> {
    let generation = fork_generation();
    let hit = LOOPS.with(|l| {
        l.borrow()
            .iter()
            .find(|c| {
                c.generation == generation
                    && !c.shut.load(Ordering::Acquire)
                    && c.event_loop.get(py).is_some_and(|lp| lp.is(event_loop))
            })
            .cloned()
    });
    if let Some(c) = hit {
        return Ok(c);
    }
    // Miss (rare): drop entries of closed loops and of a parent process,
    // then register with this loop. (Listed loops are looked at outside the
    // borrow: that runs Python code.)
    let listed: Vec<Arc<Completer>> = LOOPS.with(|l| std::mem::take(&mut *l.borrow_mut()));
    let mut keep = Vec::with_capacity(listed.len() + 1);
    for comp in listed {
        if comp.generation != generation {
            // Inherited across a fork: the parent may still use the
            // descriptor and the loop's selector; touch neither.
            std::mem::forget(comp);
            continue;
        }
        let closed = comp.shut.load(Ordering::Acquire)
            || comp.event_loop.get(py).is_none_or(|lp| {
                lp.call_method0(pyo3::intern!(py, "is_closed"))
                    .and_then(|v| v.is_truthy())
                    .unwrap_or(true)
            });
        if closed {
            // For a loop that did not drop its reader when it closed.
            comp.shut_down_and_tell(py);
        } else {
            keep.push(comp);
        }
    }
    let completer = register_completer(event_loop, generation)?;
    keep.push(completer.clone());
    LOOPS.with(|l| l.borrow_mut().append(&mut keep));
    Ok(completer)
}

/// A new completer for `event_loop`, held by the loop.
fn register_completer(event_loop: &Bound<'_, PyAny>, generation: u64) -> PyResult<Arc<Completer>> {
    let py = event_loop.py();
    let new = |notify: Option<Notifier>| -> PyResult<Bound<'_, CompletionReader>> {
        // `_ready` is an implementation detail of asyncio's `BaseEventLoop`
        // (one deque for the loop's lifetime). Anything else: no spinning.
        let deque = py.import("collections")?.getattr("deque")?;
        let ready = event_loop
            .getattr(pyo3::intern!(py, "_ready"))
            .ok()
            .filter(|r| r.get_type().is(&deque))
            .map(Bound::unbind);
        let completer = Arc::new(Completer {
            event_loop: LoopRef::new(event_loop),
            pending: parking_lot::Mutex::default(),
            shut: AtomicBool::new(false),
            queue: parking_lot::Mutex::new(Vec::new()),
            ready,
            last_spun: parking_lot::Mutex::new(None),
            signaled: AtomicBool::new(false),
            notify,
            generation,
        });
        Bound::new(
            py,
            CompletionReader {
                completer,
                held: AtomicBool::new(false),
            },
        )
    };
    #[cfg(unix)]
    if completion_queue_enabled() {
        let notify = Notifier::new()?;
        let fd = notify.raw_read_fd();
        let reader = new(Some(notify))?;
        match event_loop.call_method1(pyo3::intern!(py, "add_reader"), (fd, &reader)) {
            Ok(_) => {
                reader.get().held.store(true, Ordering::Release);
                return Ok(reader.get().completer.clone());
            }
            Err(e) if e.is_instance_of::<pyo3::exceptions::PyNotImplementedError>(py) => {}
            Err(e) => return Err(e),
        }
    }
    let reader = new(None)?;
    // A loop that has no timers either is not watched: its calls are only
    // dropped when they end.
    match call_never(event_loop, &reader) {
        Ok(()) => reader.get().held.store(true, Ordering::Release),
        Err(e) => tracing::debug!(error = %e, "fsfast: this event loop has no call_later"),
    }
    Ok(reader.get().completer.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_is_shared_and_pid_tagged() {
        let a = runtime();
        let b = runtime();
        assert!(std::ptr::eq(a, b));
        assert_eq!(a.pid(), std::process::id());
        assert_eq!(a.handle().block_on(async { 1 + 1 }), 2);
    }

    #[cfg(unix)]
    #[test]
    fn every_fork_is_counted_in_the_child_only() {
        watch_forks();
        let before = fork_generation();
        // SAFETY: the child only performs async-signal-safe operations (an
        // atomic load and `_exit`), as required after forking a
        // multi-threaded process.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork failed");
        if pid == 0 {
            let counted = fork_generation() == before + 1;
            // SAFETY: `_exit` is async-signal-safe and ends the child.
            unsafe { libc::_exit(if counted { 0 } else { 1 }) };
        }
        let mut status = 0;
        // SAFETY: waits for the child created above; `status` is valid.
        let waited = unsafe { libc::waitpid(pid, &mut status, 0) };
        assert_eq!(waited, pid);
        assert!(
            libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0,
            "the fork was not counted in the child (status {status})"
        );
        assert_eq!(fork_generation(), before, "the parent's generation changed");
    }

    // spec: none
    // Retry delays and temporary names come from this generator: a child that
    // went on with its parent's numbers would use the names its parent and
    // the parent's other children use.
    #[cfg(unix)]
    #[test]
    fn a_forked_child_draws_other_numbers_than_its_parent() {
        use fsfast_core::entropy;
        watch_forks();
        // Seeds the generator, and lets the operating system's source be
        // looked up before the fork.
        entropy::u64();
        let mut ends = [0; 2];
        // SAFETY: `ends` has room for the two descriptors.
        assert_eq!(unsafe { libc::pipe(ends.as_mut_ptr()) }, 0);
        // SAFETY: the child only makes system calls (`getrandom` for the new
        // seed, `write`, `_exit`), as required after forking a
        // multi-threaded process.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork failed");
        let own = entropy::u64();
        if pid == 0 {
            // SAFETY: `own` is eight readable bytes; `_exit` ends the child.
            unsafe {
                let n = libc::write(ends[1], (&raw const own).cast(), 8);
                libc::_exit(if n == 8 { 0 } else { 1 });
            }
        }
        let (mut childs, mut status) = (0_u64, 0);
        // SAFETY: waits for the child created above and reads what it wrote,
        // eight bytes, into `childs`; the descriptors are ours to close.
        unsafe {
            assert_eq!(libc::waitpid(pid, &mut status, 0), pid);
            assert_eq!(status, 0);
            assert_eq!(libc::read(ends[0], (&raw mut childs).cast(), 8), 8);
            libc::close(ends[0]);
            libc::close(ends[1]);
        }
        assert_ne!(childs, own);
    }

    /// The sync executor's own parker (not `std::thread::park`, see
    /// [`ThreadWaker`]): a wake-up before the park, one while parked and a
    /// timeout all return.
    #[test]
    fn thread_waker_parks_and_wakes() {
        let w = Arc::new(ThreadWaker::new());
        let waker = Waker::from(w.clone());
        waker.wake_by_ref();
        let t = Instant::now();
        w.park_timeout(Duration::from_secs(30));
        assert!(
            t.elapsed() < Duration::from_secs(5),
            "a pending wake-up is not lost"
        );
        assert!(w.woken.swap(false, Ordering::Acquire));

        // It may return early (Windows does now and then), so it is not timed:
        // but it sleeps, and without a wake-up it returns in the end.
        let t = Instant::now();
        let mut parks = 0;
        while t.elapsed() < Duration::from_millis(20) {
            w.park_timeout(Duration::from_millis(20));
            parks += 1;
        }
        assert!(parks < 20, "{parks} parks in 20 ms: it does not sleep");
        assert!(!w.woken.load(Ordering::Acquire), "nothing woke it");

        for _ in 0..200 {
            let w2 = waker.clone();
            let h = std::thread::spawn(move || w2.wake());
            while !w.woken.swap(false, Ordering::Acquire) {
                w.park_timeout(Duration::from_secs(30));
            }
            h.join().unwrap();
        }
        assert!(t.elapsed() < Duration::from_secs(20), "no wake-up was lost");
    }

    #[test]
    fn manual_fork_hook_in_same_process_keeps_runtime() {
        let a = runtime();
        let generation = fork_generation();
        after_fork_child();
        let b = runtime();
        assert!(std::ptr::eq(a, b));
        // Not a fork: objects tied to the runtime must keep their state.
        assert_eq!(fork_generation(), generation);
    }

    #[test]
    fn signal_checks_run_while_the_future_keeps_waking_itself() {
        // A future woken again at once on every poll never parks; the old
        // executor only checked signals before parking, so Ctrl-C was
        // ignored for as long as such an operation ran.
        let slot = runtime();
        let start = Instant::now();
        let fut = std::future::poll_fn(|cx| {
            if start.elapsed() >= Duration::from_millis(250) {
                return Poll::Ready(7);
            }
            cx.waker().wake_by_ref();
            Poll::Pending
        });
        let mut checks = 0;
        let out = run_with_signal_checks(slot, fut, Duration::from_millis(40), false, || {
            checks += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(out, 7);
        assert!(checks >= 3, "only {checks} signal checks in 250 ms");
    }

    #[test]
    fn a_raising_signal_check_cancels_a_parked_call() {
        struct SetOnDrop(Arc<AtomicBool>);
        impl Drop for SetOnDrop {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let slot = runtime();
        let dropped = Arc::new(AtomicBool::new(false));
        let guard = SetOnDrop(dropped.clone());
        let fut = async move {
            let _guard = guard;
            std::future::pending::<()>().await
        };
        let mut checks = 0;
        let start = Instant::now();
        let err = run_with_signal_checks(slot, fut, Duration::from_millis(20), false, || {
            checks += 1;
            if checks == 3 {
                Err(pyo3::exceptions::PyKeyboardInterrupt::new_err(()))
            } else {
                Ok(())
            }
        })
        .unwrap_err();
        assert!(start.elapsed() < Duration::from_secs(2));
        assert!(dropped.load(Ordering::SeqCst), "the future was not dropped");
        Python::attach(|py| {
            assert!(err.is_instance_of::<pyo3::exceptions::PyKeyboardInterrupt>(py))
        });
    }

    #[test]
    fn drive_works_inside_a_runtime_context() {
        let slot = runtime();
        let out = slot
            .handle()
            .block_on(async {
                // Simulates Python code reached from a runtime worker.
                drive(runtime(), async { 7 })
            })
            .unwrap();
        assert_eq!(out, 7);
    }

    #[test]
    fn executor_drives_ready_timer_blocking_and_spawned_work() {
        let slot = runtime();
        assert_eq!(drive(slot, async { 3 }).unwrap(), 3);
        // tokio timers (driven by the runtime's workers) wake us.
        let v = drive(slot, async {
            tokio::time::sleep(Duration::from_millis(5)).await;
            4
        })
        .unwrap();
        assert_eq!(v, 4);
        // Blocking-pool and spawned tasks are reachable through the context.
        let v = drive(slot, async {
            let a = tokio::task::spawn_blocking(|| 5).await.unwrap();
            let b = tokio::spawn(async { 6 }).await.unwrap();
            a + b
        })
        .unwrap();
        assert_eq!(v, 11);
        // Many wake-ups in a row (spin and park paths).
        let v = drive(slot, async {
            let mut n = 0;
            for i in 0..200u64 {
                if i % 50 == 0 {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                n += tokio::task::spawn_blocking(move || i).await.unwrap();
            }
            n
        })
        .unwrap();
        assert_eq!(v, (0..200).sum::<u64>());
    }

    /// Cost of the thread hops an awaited local call makes, printed (run
    /// with `cargo test -p fsfast-py --release -- --ignored --nocapture
    /// hop_costs`): a blocking-pool round trip from a plain thread, and an
    /// eventfd wake-up of a thread sleeping in `epoll_wait` (what waking the
    /// event loop costs).
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "timing printout, not a test"]
    fn hop_costs() {
        let slot = runtime();
        let n = 20_000u32;
        let t = Instant::now();
        for _ in 0..n {
            let h = slot.handle().spawn_blocking(|| ());
            slot.handle().block_on(h).unwrap();
        }
        let pool = t.elapsed() / n;

        let notify = Arc::new(Notifier::new().unwrap());
        let back = Arc::new(Notifier::new().unwrap());
        let wait = |fd: i32| {
            // SAFETY: epoll on descriptors owned by the notifiers above.
            unsafe {
                let ep = libc::epoll_create1(libc::EPOLL_CLOEXEC);
                let mut ev = libc::epoll_event {
                    events: libc::EPOLLIN as u32,
                    u64: 0,
                };
                libc::epoll_ctl(ep, libc::EPOLL_CTL_ADD, fd, &mut ev);
                ep
            }
        };
        let (n2, b2) = (notify.clone(), back.clone());
        let peer = std::thread::spawn(move || {
            let ep = wait(n2.raw_read_fd());
            let mut ev = libc::epoll_event { events: 0, u64: 0 };
            for _ in 0..n {
                // SAFETY: waits on the epoll instance created above.
                unsafe { libc::epoll_wait(ep, &mut ev, 1, -1) };
                n2.drain();
                b2.signal();
            }
        });
        let ep = wait(back.raw_read_fd());
        let mut ev = libc::epoll_event { events: 0, u64: 0 };
        let t = Instant::now();
        for _ in 0..n {
            notify.signal();
            // SAFETY: waits on the epoll instance created above.
            unsafe { libc::epoll_wait(ep, &mut ev, 1, -1) };
            back.drain();
        }
        let eventfd_rtt = t.elapsed() / n;
        peer.join().unwrap();
        eprintln!(
            "blocking-pool round trip: {pool:?}; eventfd+epoll ping-pong: {eventfd_rtt:?} \
             (one wake-up is about half)"
        );
    }

    #[test]
    fn sync_executor_inlines_blocking_steps_only_when_asked() {
        let slot = runtime();
        let me = std::thread::current().id();
        fn step() -> impl Future<Output = fsfast_core::Result<std::thread::ThreadId>> + Send {
            fsfast_core::blocking(|| Ok(std::thread::current().id()))
        }
        // Single operation: the step runs on this (the calling) thread.
        assert_eq!(drive_with(slot, step(), true).unwrap().unwrap(), me);
        // Batch / default: the blocking pool.
        assert_ne!(drive_with(slot, step(), false).unwrap().unwrap(), me);
        assert_ne!(drive(slot, step()).unwrap().unwrap(), me);
        // The flag does not outlive the call.
        assert!(!fsfast_core::blocking::inline_allowed());
        // From inside a runtime context the helper thread drives the
        // future; inline steps run there, never on a runtime worker.
        let on_worker = slot.handle().block_on(async {
            tokio::spawn(async move {
                let worker = std::thread::current().id();
                let ran = drive_with(runtime(), step(), true).unwrap().unwrap();
                (worker, ran)
            })
            .await
            .unwrap()
        });
        assert_ne!(on_worker.0, on_worker.1);
    }

    // ---- async completion (spawn_async) -----------------------------------

    use std::collections::HashSet;
    use std::sync::Mutex;

    use crate::out::{Converted, PyOut};

    /// Ids of test futures that were dropped before completing.
    static DROPPED: Mutex<Option<HashSet<u64>>> = Mutex::new(None);

    /// What the operations of kind "gated" wait for.
    static GATE: AtomicBool = AtomicBool::new(false);

    struct DropMark(u64, bool);

    impl Drop for DropMark {
        fn drop(&mut self) {
            if !self.1 {
                DROPPED
                    .lock()
                    .unwrap()
                    .get_or_insert_with(HashSet::new)
                    .insert(self.0);
            }
        }
    }

    fn converted(out: fsfast_core::Result<PyOut>) -> Converted {
        Converted {
            out,
            backend: crate::registry::lookup("memory").unwrap(),
        }
    }

    /// A test operation awaited from Python: `kind` selects its shape.
    #[pyfunction]
    fn op<'py>(py: Python<'py>, kind: String, id: u64) -> PyResult<Bound<'py, PyAny>> {
        spawn_async(py, op_future(kind, id))
    }

    /// `op` as loops without `add_reader` run it.
    #[pyfunction]
    fn fallback_op<'py>(py: Python<'py>, kind: String, id: u64) -> PyResult<Bound<'py, PyAny>> {
        let event_loop = running_loop(py)?;
        let completer = completer_for(py, &event_loop)?;
        spawn_async_fallback(py, event_loop, runtime(), completer, op_future(kind, id))
    }

    fn op_future(kind: String, id: u64) -> OpFuture {
        Box::pin(async move {
            let mut mark = DropMark(id, false);
            let out = match kind.as_str() {
                // Completes in the first poll.
                "ready" => Ok(PyOut::Str(format!("ready{id}"))),
                // One blocking-pool step: resolved by the loop-thread poll.
                "hop" => {
                    let v = tokio::task::spawn_blocking(move || id * 2).await.unwrap();
                    Ok(PyOut::Str(format!("hop{v}")))
                }
                // Several steps: handed over to a tokio task.
                "steps" => {
                    for _ in 0..3 {
                        tokio::time::sleep(Duration::from_millis(1)).await;
                    }
                    Ok(PyOut::Str(format!("steps{id}")))
                }
                // As "steps", but not before the test opens the gate.
                "gated" => {
                    while !GATE.load(Ordering::Acquire) {
                        tokio::time::sleep(Duration::from_millis(1)).await;
                    }
                    Ok(PyOut::Str(format!("gated{id}")))
                }
                // One short `fsfast_core::blocking` step (a local `stat`):
                // the calling thread may busy-wait for it.
                "blocking" => {
                    let v = fsfast_core::blocking(move || Ok(id * 3)).await.unwrap();
                    Ok(PyOut::Str(format!("blocking{v}")))
                }
                // A "short" step that is in fact slow: the busy-wait gives
                // up after its budget and the queue delivers the result.
                "blocking_slow" => {
                    fsfast_core::blocking(|| {
                        std::thread::sleep(Duration::from_millis(30));
                        Ok(())
                    })
                    .await
                    .unwrap();
                    Ok(PyOut::Str(format!("slow{id}")))
                }
                "error" => {
                    tokio::task::spawn_blocking(|| ()).await.unwrap();
                    Err(fsfast_core::Error::not_found(format!("/missing/{id}")))
                }
                // Never wakes: cancelled while on the loop thread.
                "never" => std::future::pending().await,
                // Wakes once, then never: cancelled while on tokio.
                "wake_then_never" => {
                    tokio::task::yield_now().await;
                    tokio::task::yield_now().await;
                    std::future::pending().await
                }
                // Panics, but not in the first poll.
                "panic" => {
                    tokio::task::yield_now().await;
                    panic!("boom {id}")
                }
                "panic_literal" => {
                    tokio::task::yield_now().await;
                    panic!("boom")
                }
                "panic_at_once" => panic!("boom"),
                // After the operation has moved to a tokio task.
                "panic_late" => {
                    for _ in 0..5 {
                        tokio::time::sleep(Duration::from_millis(1)).await;
                    }
                    panic!("boom")
                }
                other => panic!("unknown kind {other}"),
            };
            mark.1 = true;
            converted(out)
        })
    }

    /// Let the operations of kind "gated" finish, or make new ones wait.
    #[pyfunction]
    fn open_gate(open: bool) {
        GATE.store(open, Ordering::Release);
    }

    /// Whether that future was dropped; says so once (tests run their code
    /// more than once).
    #[pyfunction]
    fn dropped(id: u64) -> bool {
        DROPPED
            .lock()
            .unwrap()
            .as_mut()
            .is_some_and(|s| s.remove(&id))
    }

    /// Whether an async call made now on the running loop may busy-wait.
    #[pyfunction]
    fn spin_now(py: Python<'_>) -> PyResult<bool> {
        let lp = running_loop(py)?;
        let c = completer_for(py, &lp)?;
        Ok(c.spin_budget(py).is_some())
    }

    #[pyfunction]
    fn loops_known() -> usize {
        LOOPS.with(|l| l.borrow().len())
    }

    /// Run `code` with `op`, `dropped` and `loops_known` in its globals.
    fn run_py(code: &std::ffi::CStr) {
        Python::attach(|py| {
            let g = pyo3::types::PyDict::new(py);
            g.set_item("op", wrap_pyfunction!(op, py).unwrap()).unwrap();
            g.set_item("fallback_op", wrap_pyfunction!(fallback_op, py).unwrap())
                .unwrap();
            g.set_item("open_gate", wrap_pyfunction!(open_gate, py).unwrap())
                .unwrap();
            g.set_item("dropped", wrap_pyfunction!(dropped, py).unwrap())
                .unwrap();
            g.set_item("loops_known", wrap_pyfunction!(loops_known, py).unwrap())
                .unwrap();
            g.set_item("spin_now", wrap_pyfunction!(spin_now, py).unwrap())
                .unwrap();
            if let Err(e) = py.run(code, Some(&g), None) {
                e.display(py);
                panic!("python failed: {e}");
            }
        });
    }

    /// `run_py` with `op` as it is and, in a second run, as [`fallback_op`]:
    /// what a loop without `add_reader` gets must behave the same.
    fn run_py_on_both_bridges(code: &std::ffi::CStr) {
        run_py(code);
        let mut fallback = b"op = fallback_op\n".to_vec();
        fallback.extend_from_slice(code.to_bytes());
        run_py(&std::ffi::CString::new(fallback).unwrap());
    }

    #[test]
    fn async_results_errors_and_hand_off() {
        run_py_on_both_bridges(
            c"
import asyncio
async def main():
    assert await op('ready', 1) == 'ready1'
    assert await op('hop', 2) == 'hop4'
    assert await op('steps', 3) == 'steps3'
    try:
        await op('error', 4)
    except FileNotFoundError as e:
        assert '/missing/4' in str(e)
    else:
        raise AssertionError('no error')
    kinds = ['ready', 'hop', 'steps']
    got = await asyncio.gather(*(op(kinds[i % 3], i) for i in range(3000)))
    want = [('ready%d', 'hop%d', 'steps%d')[i % 3] % (i * 2 if i % 3 == 1 else i)
            for i in range(3000)]
    assert got == want
asyncio.run(main())
",
        );
    }

    // Unix only: the busy-wait belongs to the completion queue, which Windows'
    // default event loop cannot have (`register_completer`). Calls go through
    // `spawn_async_fallback` there, which never waits; the other tests of this
    // module cover it.
    #[cfg(unix)]
    #[test]
    fn async_busy_waits_for_short_blocking_steps_only_when_the_loop_is_idle() {
        assert_eq!(async_spin(), Duration::from_micros(DEFAULT_ASYNC_SPIN_US));
        run_py(
            c"
import asyncio, time
async def main():
    loop = asyncio.get_running_loop()
    # Idle loop: the step is usually waited for on this thread and the
    # future comes back resolved (timing-dependent, so not every time).
    done_at_once = 0
    for i in range(3000):
        f = op('blocking', i)
        done_at_once += f.done()
        assert await f == 'blocking%d' % (3 * i)
        del f  # a held result would stop the next call from spinning
        if done_at_once >= 10:
            break
    assert done_at_once >= 10, 'rarely resolved by the busy-wait'
    # Other callbacks ready (e.g. gather's tasks): no busy-wait, the
    # results come through the completion queue. (Whether a given call
    # completes at once is timing-dependent: under load a busy pool thread
    # can finish the step before the first poll ends. So the decision is
    # checked, plus the results.)
    assert spin_now()
    loop.call_soon(lambda: None)
    assert not spin_now()
    f = op('blocking', 1000)
    assert await f == 'blocking3000'
    del f
    await asyncio.sleep(0)  # the call may not have yielded: run the lambda
    assert spin_now()
    # Awaitables created up front (a batch): once a busy-waited result is
    # held unconsumed, the rest of the batch does not spin and overlaps.
    # (A result may also be ready at the first poll, without a busy-wait;
    # that one is not remembered, hence the spin_now() in the condition.)
    for attempt in range(3000):
        futs = [op('blocking', 2000)]
        if futs[0].done() and not spin_now():
            break
        await futs[0]
    assert futs[0].done() and not spin_now(), 'never resolved by the busy-wait'
    futs += [op('blocking', 2000 + i) for i in range(1, 20)]
    assert not spin_now()
    assert await asyncio.gather(*futs) == ['blocking%d' % (3 * (2000 + i)) for i in range(20)]
    del futs
    # The batch's results are gone (asyncio keeps the finished gather, and
    # so its children, reachable until the task next waits on a future):
    # calls spin again.
    await asyncio.sleep(0.001)
    assert spin_now()
    # The busy-wait is bounded: a slow (30 ms) step returns a pending
    # future, long before it completes.
    t = time.perf_counter()
    f = op('blocking_slow', 7)
    assert not f.done()
    assert await f == 'slow7'
    assert time.perf_counter() - t >= 0.03
    # Timers and I/O (no blocking step) never trigger it.
    f = op('steps', 8)
    assert not f.done()
    assert await f == 'steps8'
    # Mixed concurrent batch.
    kinds = ['blocking', 'hop', 'ready', 'blocking_slow']
    got = await asyncio.gather(*(op(kinds[i % 4], i) for i in range(40)))
    want = [('blocking%d' % (3 * i), 'hop%d' % (2 * i), 'ready%d' % i, 'slow%d' % i)[i % 4]
            for i in range(40)]
    assert got == want
asyncio.run(main())
",
        );
    }

    #[test]
    fn async_without_a_running_loop_raises_before_polling() {
        run_py_on_both_bridges(
            c"
try:
    op('never', 900)
except RuntimeError as e:
    assert str(e) == 'no running event loop', e
else:
    raise AssertionError('no RuntimeError')
assert not dropped(900)
",
        );
    }

    #[test]
    fn cancelling_drops_the_rust_future_in_both_stages() {
        run_py_on_both_bridges(
            c"
import asyncio, time
async def main():
    for kind, i in (('never', 101), ('wake_then_never', 102)):
        try:
            await asyncio.wait_for(op(kind, i), 0.05)
        except asyncio.TimeoutError:
            pass
        else:
            raise AssertionError('completed')
        deadline = time.monotonic() + 5
        while not dropped(i):
            assert time.monotonic() < deadline, f'{kind} future not dropped'
            await asyncio.sleep(0.01)
    # A cancelled task does not disturb others completing in the same batch.
    t = asyncio.ensure_future(op('hop', 103))
    t.cancel()
    assert await op('hop', 104) == 'hop208'
asyncio.run(main())
",
        );
    }

    #[test]
    fn loops_alternating_on_one_thread_keep_their_completions() {
        run_py(
            c"
import asyncio
async def call(kind, i):
    return await op(kind, i)
a = asyncio.new_event_loop()
b = asyncio.new_event_loop()
try:
    # A background operation on loop a, still pending when b runs.
    ta = a.create_task(call('steps', 201))
    a.run_until_complete(asyncio.sleep(0))
    assert not ta.done()
    assert b.run_until_complete(call('hop', 202)) == 'hop404'
    assert a.run_until_complete(ta) == 'steps201'
    assert a.run_until_complete(call('hop', 203)) == 'hop406'
finally:
    a.close()
    b.close()
# Closed loops are forgotten on the next new loop; repeated asyncio.run
# calls do not accumulate.
for i in range(50):
    assert asyncio.run(call('hop', 300 + i)) == 'hop%d' % (2 * (300 + i))
assert loops_known() <= 2, loops_known()
",
        );
    }

    #[test]
    fn event_loops_on_several_threads() {
        run_py_on_both_bridges(
            c"
import asyncio, threading
errors = []
def worker(k):
    try:
        async def main():
            r = await asyncio.gather(*(op('hop', k * 1000 + i) for i in range(300)))
            assert r == ['hop%d' % (2 * (k * 1000 + i)) for i in range(300)]
        asyncio.run(main())
    except BaseException as e:
        errors.append(e)
ts = [threading.Thread(target=worker, args=(k,)) for k in range(4)]
for t in ts: t.start()
for t in ts: t.join()
assert not errors, errors
",
        );
    }

    // ---- the bridge for loops without `add_reader` -------------------------

    // spec: none
    // Python's documentation, asyncio-platforms: `ProactorEventLoop` does not
    // support `add_reader`. It inherits the method of `AbstractEventLoop`
    // (Lib/asyncio/events.py), which raises `NotImplementedError`;
    // `spawn_async` then takes the other bridge, on the same loop, for good.
    #[test]
    fn a_loop_without_add_reader_uses_the_fallback() {
        run_py(
            c"
import asyncio
class NoReader(asyncio.SelectorEventLoop):
    asked = 0
    def add_reader(self, *args):
        self.asked += 1
        raise NotImplementedError
    def call_soon_threadsafe(self, *args, **kwargs):
        self.woken = True
        return super().call_soon_threadsafe(*args, **kwargs)
async def main():
    kinds = ['ready', 'hop', 'steps']
    got = await asyncio.gather(*(op(kinds[i % 3], i) for i in range(300)))
    want = [('ready%d', 'hop%d', 'steps%d')[i % 3] % (i * 2 if i % 3 == 1 else i)
            for i in range(300)]
    assert got == want
loop = NoReader()
loop.run_until_complete(main())
loop.close()
assert loop.woken
",
        );
    }

    // spec: none
    // Python's documentation, asyncio-future: `set_result` "raises an
    // InvalidStateError error if the Future is already done", and a cancelled
    // future is done. So cancelling at any moment, also while the result is on
    // its way, leaves nothing in the loop's exception handler.
    #[test]
    fn a_cancelled_fallback_future_is_left_alone() {
        run_py(
            c"
import asyncio, random
errors = []
async def main():
    asyncio.get_running_loop().set_exception_handler(lambda loop, ctx: errors.append(ctx))
    rng = random.Random(7)
    done = cancelled = 0
    for i in range(3000):
        f = fallback_op('hop', 10000 + i)
        await asyncio.sleep(0)
        for _ in range(rng.randrange(400)):
            pass
        if f.cancel():
            cancelled += 1
            assert f.cancelled()
        else:
            done += 1
            assert f.result() == 'hop%d' % (20000 + 2 * i)
    await asyncio.sleep(0.05)
    assert cancelled > 100, (done, cancelled)
asyncio.run(main())
assert not errors, errors[0]
",
        );
    }

    // spec: none
    // As the `pyo3-async-runtimes` crate, which this bridge replaced: a panic
    // of the Rust future is raised where it is awaited. (Its message is ours:
    // the crate always said "unknown error".)
    #[test]
    fn a_panic_is_raised_where_the_result_is_awaited() {
        run_py_on_both_bridges(
            c"
import asyncio
async def main():
    kinds = (('panic', 'boom 20005'), ('panic_literal', 'boom'),
             ('panic_at_once', 'boom'), ('panic_late', 'boom'))
    for kind, message in kinds:
        try:
            await asyncio.wait_for(op(kind, 20005), 10)
        except asyncio.TimeoutError:
            raise AssertionError('never resolved')
        except Exception as e:
            assert type(e).__name__ == 'RustPanic', type(e)
            assert str(e) == 'rust future panicked: ' + message, e
        else:
            raise AssertionError('no error')
        assert dropped(20005)
    # Nobody else's result is lost, also of those that end together with it.
    many = [op('panic' if i % 3 == 0 else 'hop', 20100 + i) for i in range(60)]
    got = await asyncio.wait_for(asyncio.gather(*many, return_exceptions=True), 10)
    for i, x in enumerate(got):
        want = 'rust future panicked: boom %d' if i % 3 == 0 else 'hop%d'
        assert str(x) == want % ((20100 + i) * (1 if i % 3 == 0 else 2)), (i, x)
    assert await op('hop', 6) == 'hop12'
asyncio.run(main())
",
        );
    }

    // spec: none
    // Python's documentation, asyncio-eventloop: `call_soon_threadsafe`
    // "raises RuntimeError if called on a loop that's been closed. This can
    // happen on a secondary thread when the main application is shutting
    // down." The results of running operations are lost and nothing else
    // suffers.
    #[test]
    fn a_loop_closed_before_the_result_harms_nothing() {
        run_py_on_both_bridges(
            c"
import asyncio, io, sys, time
stderr, sys.stderr = sys.stderr, io.StringIO()
try:
    loop = asyncio.new_event_loop()
    open_gate(False)
    async def start():
        futs = [op('gated', 400 + i) for i in range(20)]
        await asyncio.sleep(0.02)
        return futs
    futs = loop.run_until_complete(start())
    loop.close()
    open_gate(True)
    time.sleep(0.2)
    async def main():
        return await op('hop', 420)
    assert asyncio.run(main()) == 'hop840'
    assert not any(f.done() for f in futs)
    del futs
finally:
    sys.stderr = stderr
",
        );
    }

    // spec: none
    // PEP 567: a task keeps its own context, and `call_soon_threadsafe` runs a
    // callback in the context it is given. The awaiting task keeps its context
    // variables, and code that runs when the future is resolved (here a future class of the loop's own) sees
    // them too, on the loop's thread.
    #[test]
    fn the_fallback_resolves_in_the_callers_context() {
        run_py(
            c"
import asyncio, contextvars, threading
var = contextvars.ContextVar('var', default='unset')
seen = []
class Future(asyncio.Future):
    def set_result(self, value):
        seen.append((var.get(), threading.get_ident()))
        super().set_result(value)
class Loop(asyncio.SelectorEventLoop):
    def create_future(self):
        return Future(loop=self)
async def call(i):
    var.set(i)
    assert await fallback_op('hop', i) == 'hop%d' % (2 * i)
    assert var.get() == i
async def main():
    await asyncio.gather(*(call(i) for i in range(50)))
    assert var.get() == 'unset'
loop = Loop()
loop.run_until_complete(main())
loop.close()
assert {t for _, t in seen} == {threading.get_ident()}
assert sorted(v for v, _ in seen) == list(range(50)), seen
",
        );
    }

    // spec: none
    // fsfast's own promise: a call nobody can ever await again is dropped,
    // on the loop thread's side ('never': no wake-up, the future is still
    // there) and on tokio's ('wake_then_never'), by closing the loop and by
    // collecting it.
    #[test]
    fn an_abandoned_loop_drops_its_operations() {
        run_py_on_both_bridges(
            c"
import asyncio, gc, time, warnings, weakref
def gone(ids):
    left = set(ids)
    for _ in range(500):
        left -= {i for i in left if dropped(i)}
        if not left:
            return True
        time.sleep(0.01)
    return False

for n, close in enumerate((True, False)):
    loop = asyncio.new_event_loop()
    async def start(base):
        futs = [op(kind, base + i)
                for i, kind in enumerate(['never', 'wake_then_never'] * 3)]
        await asyncio.sleep(0.02)
        return futs
    base = 30000 + 100 * n + (50 if op is fallback_op else 0)
    futs = loop.run_until_complete(start(base))
    assert not any(dropped(base + i) for i in range(6))
    if close:
        loop.close()
    else:
        ref = weakref.ref(loop)
        with warnings.catch_warnings():
            warnings.simplefilter('ignore', ResourceWarning)
            del loop, futs
            gc.collect()
        assert ref() is None
    assert gone(range(base, base + 6)), close
",
        );
    }
}
