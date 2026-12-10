//! Phase 0 spike 2 (docs/DST_PLAN.md sections 4.6 and 12; results in
//! docs/dst/spikes.md): shuttle and its tokio companion (`shuttle-tokio`
//! with the `shuttle` feature) against the plan's fixed list —
//! `Semaphore::acquire_many`, `Notify`, `sync::Mutex`, `time::sleep`,
//! `spawn` — and one shuttle model of an fsfast primitive.
//!
//! The model runs the *production source* of fsfast-engine's
//! `ElasticSemaphore` (the debt accounting under both `MemoryBudget` and
//! the AIMD limiter): build.rs copies crates/fsfast-engine/src/elastic.rs
//! with its two imports pointed at shuttle's atomics (every load and CAS is
//! a scheduling point) and at [`semaphore::Semaphore`], a small
//! reimplementation of the tokio semaphore semantics `elastic.rs` relies
//! on (FIFO queue, incremental grants to the head waiter, a cancelled
//! waiter's partial grant going back, `forget_permits`) on top of shuttle's
//! mutex. shuttle-tokio's own `Semaphore` cannot stand in: it has no
//! `forget_permits` and grants all-or-nothing, so the cancellation path the
//! module documents would not exist in the model.

use std::sync::Arc;
use std::time::Duration;

use shuttle::sync::atomic::{AtomicUsize, Ordering};

const ITERS: usize = 2000;

// ---------------------------------------------------------------------------
// The fixed list, one probe per primitive, run under shuttle-tokio.
// ---------------------------------------------------------------------------

/// `Semaphore::acquire_many`: modelled (shuttle's `BatchSemaphore`, strictly
/// fair). Concurrent multi-permit holders never exceed the capacity.
#[test]
fn shuttle_tokio_semaphore_acquire_many() {
    shuttle::check_random(
        || {
            shuttle::future::block_on(async {
                let sem = Arc::new(shuttle_tokio::sync::Semaphore::new(5));
                let held = Arc::new(AtomicUsize::new(0));
                let mut tasks = Vec::new();
                for k in [2u32, 3, 4] {
                    let (sem, held) = (sem.clone(), held.clone());
                    tasks.push(shuttle_tokio::spawn(async move {
                        let p = sem.acquire_many(k).await.expect("open");
                        let now = held.fetch_add(k as usize, Ordering::SeqCst) + k as usize;
                        assert!(now <= 5, "{now} permits held");
                        shuttle_tokio::task::yield_now().await;
                        held.fetch_sub(k as usize, Ordering::SeqCst);
                        drop(p);
                    }));
                }
                for t in tasks {
                    t.await.expect("task");
                }
                assert_eq!(sem.available_permits(), 5);
            })
        },
        ITERS,
    );
}

/// `Notify`: modelled, including the stored permit of `notify_one`.
#[test]
fn shuttle_tokio_notify() {
    shuttle::check_random(
        || {
            shuttle::future::block_on(async {
                let n = Arc::new(shuttle_tokio::sync::Notify::new());
                let flag = Arc::new(AtomicUsize::new(0));
                let (n2, f2) = (n.clone(), flag.clone());
                let waiter = shuttle_tokio::spawn(async move {
                    while f2.load(Ordering::SeqCst) == 0 {
                        n2.notified().await;
                    }
                });
                flag.store(1, Ordering::SeqCst);
                n.notify_one();
                waiter.await.expect("waiter");
            })
        },
        ITERS,
    );
}

/// The same probe with the classic lost wake-up (`notify_waiters` stores no
/// permit): shuttle finds the deadlock, so `Notify` semantics are modelled
/// precisely enough to catch misuse.
#[test]
fn shuttle_tokio_notify_lost_wakeup_is_found() {
    let r = std::panic::catch_unwind(|| {
        shuttle::check_random(
            || {
                shuttle::future::block_on(async {
                    let n = Arc::new(shuttle_tokio::sync::Notify::new());
                    let flag = Arc::new(AtomicUsize::new(0));
                    let (n2, f2) = (n.clone(), flag.clone());
                    let waiter = shuttle_tokio::spawn(async move {
                        while f2.load(Ordering::SeqCst) == 0 {
                            n2.notified().await;
                        }
                    });
                    flag.store(1, Ordering::SeqCst);
                    n.notify_waiters();
                    waiter.await.expect("waiter");
                })
            },
            ITERS,
        )
    });
    assert!(r.is_err(), "the lost wake-up must be found");
}

/// `sync::Mutex`: modelled.
#[test]
fn shuttle_tokio_mutex() {
    shuttle::check_random(
        || {
            shuttle::future::block_on(async {
                let m = Arc::new(shuttle_tokio::sync::Mutex::new(0u32));
                let mut tasks = Vec::new();
                for _ in 0..3 {
                    let m = m.clone();
                    tasks.push(shuttle_tokio::spawn(async move {
                        let mut g = m.lock().await;
                        let v = *g;
                        shuttle_tokio::task::yield_now().await;
                        *g = v + 1;
                    }));
                }
                for t in tasks {
                    t.await.expect("task");
                }
                assert_eq!(*m.lock().await, 3);
            })
        },
        ITERS,
    );
}

/// `spawn` (and `JoinHandle`, `abort`): modelled as shuttle tasks.
#[test]
fn shuttle_tokio_spawn() {
    shuttle::check_random(
        || {
            shuttle::future::block_on(async {
                let a = shuttle_tokio::spawn(async { 1u32 });
                let b = shuttle_tokio::spawn(std::future::pending::<u32>());
                b.abort();
                assert_eq!(a.await.expect("a"), 1);
                assert!(b.await.expect_err("aborted").is_cancelled());
            })
        },
        ITERS,
    );
}

/// `time::sleep` is NOT modelled: there is no clock. `sleep` completes after
/// one yield whatever its duration (unless it is longer than a year, then it
/// never completes), `Instant` is tokio's, i.e. the real monotonic clock
/// outside a runtime, and a `timeout` only fires when the test calls
/// `trigger_timeouts`.
#[test]
fn shuttle_tokio_time_is_not_modelled() {
    shuttle::check_random(
        || {
            shuttle::future::block_on(async {
                let t0 = shuttle_tokio::time::Instant::now();
                shuttle_tokio::time::sleep(Duration::from_secs(3600)).await;
                // An hour of sleep took (almost) no time on the real clock,
                // and no virtual clock exists to have advanced.
                assert!(t0.elapsed() < Duration::from_secs(60));
            })
        },
        10,
    );
    // A timeout around a future that never completes does not fire by
    // itself: shuttle reports a deadlock.
    let r = std::panic::catch_unwind(|| {
        shuttle::check_random(
            || {
                shuttle::future::block_on(async {
                    let _ = shuttle_tokio::time::timeout(
                        Duration::from_millis(1),
                        std::future::pending::<()>(),
                    )
                    .await;
                })
            },
            1,
        )
    });
    assert!(r.is_err(), "an unexpired timeout deadlocks under shuttle");
}

// ---------------------------------------------------------------------------
// The model: production ElasticSemaphore over a tokio-semantics semaphore.
// ---------------------------------------------------------------------------

/// tokio's `Semaphore` semantics, as far as `elastic.rs` uses them, on
/// shuttle's mutex: one critical section per operation (tokio's own
/// operations are atomic too), permits handed to the FIFO head waiter as
/// they are released, possibly in part, and a dropped waiter's partial
/// grant released again.
mod semaphore {
    use std::collections::VecDeque;
    use std::future::Future;
    use std::pin::Pin;
    use std::task::{Context, Poll, Waker};

    use shuttle::sync::Mutex;

    #[derive(Debug, Default)]
    struct Waiter {
        id: u64,
        need: usize,
        assigned: usize,
        waker: Option<Waker>,
    }

    #[derive(Debug, Default)]
    struct State {
        permits: usize,
        queue: VecDeque<Waiter>,
        next_id: u64,
    }

    impl State {
        /// Release `n` permits: FIFO to the waiters, the rest to the pool.
        fn release(&mut self, mut n: usize) {
            for w in self.queue.iter_mut() {
                if n == 0 {
                    break;
                }
                let give = n.min(w.need - w.assigned);
                w.assigned += give;
                n -= give;
                if w.assigned == w.need {
                    if let Some(k) = w.waker.take() {
                        k.wake();
                    }
                } else {
                    // The head is not yet satisfied: nobody behind it may
                    // overtake it (tokio is FIFO-fair).
                    break;
                }
            }
            self.permits += n;
        }
    }

    /// See the module docs.
    #[derive(Debug)]
    pub struct Semaphore {
        state: Mutex<State>,
    }

    /// Never returned (the model never closes the semaphore).
    #[derive(Debug)]
    pub struct AcquireError;

    /// No permits available right now.
    #[derive(Debug)]
    pub struct TryAcquireError;

    /// Permits held; `elastic.rs` always forgets them.
    #[derive(Debug)]
    pub struct Permit;

    impl Permit {
        pub fn forget(self) {}
    }

    impl Semaphore {
        pub const MAX_PERMITS: usize = usize::MAX >> 3;

        pub fn new(permits: usize) -> Self {
            Semaphore {
                state: Mutex::new(State {
                    permits,
                    ..State::default()
                }),
            }
        }

        fn lock(&self) -> shuttle::sync::MutexGuard<'_, State> {
            self.state.lock().unwrap_or_else(|e| e.into_inner())
        }

        pub fn available_permits(&self) -> usize {
            self.lock().permits
        }

        pub fn add_permits(&self, n: usize) {
            self.lock().release(n);
        }

        pub fn forget_permits(&self, n: usize) -> usize {
            let mut s = self.lock();
            let got = s.permits.min(n);
            s.permits -= got;
            got
        }

        pub fn try_acquire_many(&self, n: u32) -> Result<Permit, TryAcquireError> {
            let mut s = self.lock();
            let n = n as usize;
            if s.permits >= n {
                s.permits -= n;
                Ok(Permit)
            } else {
                Err(TryAcquireError)
            }
        }

        pub fn acquire_many(&self, n: u32) -> Acquire<'_> {
            Acquire {
                sem: self,
                need: n as usize,
                id: None,
                done: false,
            }
        }
    }

    /// The `acquire_many` future.
    pub struct Acquire<'a> {
        sem: &'a Semaphore,
        need: usize,
        id: Option<u64>,
        done: bool,
    }

    impl Future for Acquire<'_> {
        type Output = Result<Permit, AcquireError>;

        fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
            let sem = self.sem;
            let mut s = sem.lock();
            match self.id {
                None => {
                    // Take what is there now and queue for the rest, as
                    // tokio does. Permits are only ever left in the pool
                    // when no waiter is unsatisfied (`release` serves the
                    // queue first), so this cannot overtake anyone.
                    let take = s.permits.min(self.need);
                    s.permits -= take;
                    if take == self.need {
                        self.done = true;
                        return Poll::Ready(Ok(Permit));
                    }
                    let id = s.next_id;
                    s.next_id += 1;
                    s.queue.push_back(Waiter {
                        id,
                        need: self.need,
                        assigned: take,
                        waker: Some(cx.waker().clone()),
                    });
                    self.id = Some(id);
                    Poll::Pending
                }
                Some(id) => {
                    let i = s.queue.iter().position(|w| w.id == id).expect("queued");
                    if s.queue[i].assigned == s.queue[i].need {
                        s.queue.remove(i);
                        drop(s);
                        self.done = true;
                        self.id = None;
                        return Poll::Ready(Ok(Permit));
                    }
                    s.queue[i].waker = Some(cx.waker().clone());
                    Poll::Pending
                }
            }
        }
    }

    impl Drop for Acquire<'_> {
        fn drop(&mut self) {
            if self.done {
                return;
            }
            if let Some(id) = self.id {
                // Cancelled while queued: its partial grant goes back (and
                // on to the next waiters), as in tokio.
                let mut s = self.sem.lock();
                if let Some(i) = s.queue.iter().position(|w| w.id == id) {
                    let w = s.queue.remove(i).expect("present");
                    s.release(w.assigned);
                }
            }
        }
    }
}

#[allow(dead_code, clippy::all)]
mod elastic {
    include!(concat!(env!("OUT_DIR"), "/elastic_model.rs"));
}

#[allow(dead_code, clippy::all)]
mod elastic_mutant {
    include!(concat!(env!("OUT_DIR"), "/elastic_mutant.rs"));
}

/// The scenario every schedule runs: capacity 4; two holders, a
/// speculative `try_acquire`, a waiter cancelled after a couple of yields
/// (its partial grant bypasses `give`, the path the module documents),
/// and a resize that shrinks the capacity by 2 while permits are held and
/// later grows it by 1. Checked at the end: the invariant
/// `available + held - debt == capacity` with nothing held, and that
/// everything finished (shuttle reports a deadlock otherwise).
macro_rules! scenario {
    ($m:ident) => {{
        use $m::ElasticSemaphore;
        shuttle::future::block_on(async {
            let s = Arc::new(ElasticSemaphore::new(4));
            let mut tasks = Vec::new();
            for n in [3u32, 2] {
                let s = s.clone();
                tasks.push(shuttle::future::spawn(async move {
                    s.acquire(n).await;
                    shuttle::future::yield_now().await;
                    s.give(n as usize);
                }));
            }
            {
                let s = s.clone();
                tasks.push(shuttle::future::spawn(async move {
                    if s.try_acquire(1) {
                        s.give(1);
                    }
                }));
            }
            {
                let s = s.clone();
                tasks.push(shuttle::future::spawn(async move {
                    let acq = std::pin::pin!(s.acquire(4));
                    let cancel = std::pin::pin!(async {
                        shuttle::future::yield_now().await;
                        shuttle::future::yield_now().await;
                    });
                    match futures::future::select(acq, cancel).await {
                        futures::future::Either::Left(((), _)) => s.give(4),
                        futures::future::Either::Right(((), _)) => {}
                    }
                }));
            }
            {
                let s = s.clone();
                tasks.push(shuttle::future::spawn(async move {
                    s.take(2);
                    shuttle::future::yield_now().await;
                    s.give(1);
                }));
            }
            for t in tasks {
                t.await.expect("task");
            }
            let capacity = 4 - 2 + 1;
            assert_eq!(
                s.raw_available() as isize - s.debt() as isize,
                capacity,
                "available {} debt {}: permits lost or created",
                s.raw_available(),
                s.debt()
            );
            assert_eq!(s.available(), capacity as usize);
        })
    }};
}

/// The production `ElasticSemaphore` passes random and PCT schedules.
#[test]
fn elastic_semaphore_model() {
    shuttle::check_random(|| scenario!(elastic), ITERS * 5);
    shuttle::check_pct(|| scenario!(elastic), ITERS * 5, 3);
}

/// Proof of teeth: the model catches the mutant (excess permits not
/// returned in `reconcile` when another thread repaid concurrently).
/// Measured: 3 of 200 random schedules (seeds 0..200) catch it.
#[test]
fn elastic_semaphore_mutant_is_caught() {
    let r = std::panic::catch_unwind(|| {
        // About 1.5% of random schedules expose it (as a deadlock: the
        // leaked permits leave the 3-permit holder waiting forever); depth-3
        // PCT found it in none of 200 schedules, so random goes first.
        shuttle::check_random(|| scenario!(elastic_mutant), ITERS * 25);
        shuttle::check_pct(|| scenario!(elastic_mutant), ITERS * 25, 3);
    });
    assert!(r.is_err(), "the mutant survived");
}
