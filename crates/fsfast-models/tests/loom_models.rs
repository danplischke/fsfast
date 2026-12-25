//! loom models (exhaustive up to a preemption bound) of the synchronous
//! paths of the engine's state machines: the elastic semaphore's debt
//! accounting, the AIMD window's CAS loops wired to it as `aimd.rs` wires
//! them, and the memory budget's resize against acquisitions.
//!
//! Each scenario runs against the production sources (`base`, must pass)
//! and against the mutants it is meant to catch (must fail).
//! docs/dst/concurrency.md has the table. Bound:
//! `FSFAST_LOOM_PREEMPTIONS` (default 3, `0` = exhaustive).

use std::future::Future;
use std::pin::pin;
use std::task::{Context, Poll, Waker};

use fsfast_models::under_loom as m;
use fsfast_models::{budget, expect_caught};
use loom::sync::Arc;
use loom::thread;

/// Explore `f` under loom; prints the number of executions explored (shown
/// with `--nocapture`).
fn model(f: impl Fn() + Sync + Send + 'static) {
    let runs = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = runs.clone();
    budget::loom_builder().check(move || {
        counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        f();
    });
    eprintln!(
        "loom: {} executions (preemption bound {:?})",
        runs.load(std::sync::atomic::Ordering::Relaxed),
        budget::loom_preemptions()
    );
}

/// Poll a future once with a no-op waker (setup only, single-threaded).
fn poll_once<F: Future>(f: std::pin::Pin<&mut F>) -> Poll<F::Output> {
    f.poll(&mut Context::from_waker(Waker::noop()))
}

// ---------------------------------------------------------------------------
// Elastic semaphore
// ---------------------------------------------------------------------------

/// Capacity 4. One thread takes everything speculatively and gives it back;
/// another shrinks the capacity by one and grows it again. Debt that
/// appears between `try_acquire`'s reconcile and its repay must take the
/// grant's excess back to the pool. End: 4 permits, no debt.
macro_rules! elastic_try_vs_take {
    ($v:ident) => {
        || {
            use m::$v::elastic::ElasticSemaphore;
            let s = Arc::new(ElasticSemaphore::new(4));
            let a = {
                let s = s.clone();
                thread::spawn(move || {
                    if s.try_acquire(4) {
                        s.give(4);
                    }
                })
            };
            s.take(1);
            s.give(1);
            a.join().unwrap();
            assert_eq!(
                (s.raw_available(), s.debt()),
                (4, 0),
                "permits lost or created (raw, debt)"
            );
        }
    };
}

/// Permits sitting in the pool while debt is outstanding (the state a
/// cancelled waiter's partial grant leaves): `try_acquire`'s reconcile
/// forgets them to repay the debt while another thread's `give` repays
/// part of it. Built as in production: a waiter granted its permits is
/// dropped after a shrink. Capacity after the scenario: 1.
macro_rules! elastic_reconcile_vs_give {
    ($v:ident) => {
        || {
            use m::$v::elastic::ElasticSemaphore;
            let s = Arc::new(ElasticSemaphore::new(2));
            assert!(s.try_acquire(2));
            {
                let mut w = pin!(s.acquire(2));
                assert!(poll_once(w.as_mut()).is_pending());
                s.give(2); // granted to the queued waiter
                s.take(2); // shrink to 0: all of it debt
            } // the waiter is cancelled: its 2 permits go back raw
            assert_eq!((s.raw_available(), s.debt()), (2, 2));
            let a = {
                let s = s.clone();
                thread::spawn(move || {
                    if s.try_acquire(1) {
                        s.give(1);
                    }
                })
            };
            s.give(1); // grow to 1
            a.join().unwrap();
            assert_eq!(
                (s.raw_available(), s.debt()),
                (1, 0),
                "permits lost or created (raw, debt)"
            );
        }
    };
}

/// Two releases race to repay one permit of debt: exactly one repays, the
/// other returns its permit to the pool.
macro_rules! elastic_concurrent_repay {
    ($v:ident) => {
        || {
            use m::$v::elastic::ElasticSemaphore;
            let s = Arc::new(ElasticSemaphore::new(2));
            assert!(s.try_acquire(2));
            s.take(1); // shrink to 1 while both are held: debt 1
            let a = {
                let s = s.clone();
                thread::spawn(move || s.give(1))
            };
            s.give(1);
            a.join().unwrap();
            assert_eq!(s.debt(), 0, "debt counter wrapped");
            assert_eq!(s.raw_available(), 1);
        }
    };
}

#[test]
fn elastic_try_vs_take_base() {
    model(elastic_try_vs_take!(base));
}

#[test]
fn elastic_reconcile_vs_give_base() {
    model(elastic_reconcile_vs_give!(base));
}

#[test]
fn elastic_concurrent_repay_base() {
    model(elastic_concurrent_repay!(base));
}

#[test]
fn elastic_mutants_are_caught() {
    expect_caught("permit_leak", || model(elastic_try_vs_take!(permit_leak)));
    expect_caught("double_release", || {
        model(elastic_reconcile_vs_give!(double_release))
    });
    expect_caught("budget_underflow", || {
        model(elastic_concurrent_repay!(budget_underflow))
    });
    expect_caught("budget_underflow", || {
        model(elastic_reconcile_vs_give!(budget_underflow))
    });
}

// ---------------------------------------------------------------------------
// AIMD window over the elastic semaphore
// ---------------------------------------------------------------------------

/// `aimd.rs` wiring: an increase adds one permit right after its CAS, a
/// decrease removes `from - to` right after its CAS. Limit 2 (1..=4): one
/// thread completes a window of two utilized successes (grows to 3) while
/// another reports a throttle from epoch 0 (halves). With no permit held,
/// the permits must equal the limit whatever the interleaving.
macro_rules! aimd_grow_vs_shrink {
    ($v:ident) => {
        || {
            use m::$v::elastic::ElasticSemaphore;
            use m::$v::window::Window;
            struct Lim {
                w: Window,
                sem: ElasticSemaphore,
            }
            let l = Arc::new(Lim {
                w: Window::new(2),
                sem: ElasticSemaphore::new(2),
            });
            let a = {
                let l = l.clone();
                thread::spawn(move || {
                    for _ in 0..2 {
                        l.w.count_success(4, |_| l.sem.give(1));
                    }
                })
            };
            let won = l.w.decrease(0, 0.5, 1, |from, to| l.sem.take(from - to));
            a.join().unwrap();
            assert!(won, "the only decrease of epoch 0");
            let limit = l.w.limit();
            assert!((1..=4).contains(&limit), "limit {limit}");
            assert_eq!(
                l.sem.raw_available() as isize - l.sem.debt() as isize,
                limit as isize,
                "permits do not match the limit"
            );
        }
    };
}

/// Two throttles from the same epoch: one decrease only.
macro_rules! aimd_one_decrease_per_epoch {
    ($v:ident) => {
        || {
            use m::$v::window::Window;
            let w = Arc::new(Window::new(8));
            let a = {
                let w = w.clone();
                thread::spawn(move || w.decrease(0, 0.5, 1, |_, _| {}))
            };
            let b = w.decrease(0, 0.5, 1, |_, _| {});
            let a = a.join().unwrap();
            assert!(a ^ b, "exactly one winner");
            assert_eq!((w.limit(), w.epoch()), (4, 1));
        }
    };
}

/// Three utilized successes at limit 2 (one window and a half): exactly
/// one increase, whatever the interleaving. The success counter's reset
/// CAS is what stops two threads that both counted `s >= limit` from both
/// growing the limit (added by the p1-concurrency review: no other
/// scenario asserts "one increase per window").
macro_rules! aimd_one_increase_per_window {
    ($v:ident) => {
        || {
            use m::$v::window::Window;
            let w = Arc::new(Window::new(2));
            let ts: Vec<_> = (0..2)
                .map(|_| {
                    let w = w.clone();
                    thread::spawn(move || w.count_success(10, |_| {}))
                })
                .collect();
            w.count_success(10, |_| {});
            for t in ts {
                t.join().unwrap();
            }
            assert_eq!(w.limit(), 3, "one increase per window of successes");
        }
    };
}

/// Slow start near its bound: limit 2, three utilized successes at once,
/// bound 3 either as the maximum (the user's ceiling; threshold unbounded)
/// or as the slow-start threshold (maximum 10). Each slow-start success
/// grows the limit by one, but only through `increase`'s CAS bounded by
/// `min(threshold, max)`, so the limit ends at exactly 3 and the permits
/// match it, whatever the interleaving (once at the threshold the other
/// successes count additively: 2 < 3, no growth).
macro_rules! aimd_slow_start_capped {
    ($v:ident, $threshold:expr, $max:expr) => {
        || {
            use m::$v::elastic::ElasticSemaphore;
            use m::$v::window::Window;
            struct Lim {
                w: Window,
                sem: ElasticSemaphore,
            }
            let l = Arc::new(Lim {
                w: Window::with_slow_start(2, $threshold),
                sem: ElasticSemaphore::new(2),
            });
            let ts: Vec<_> = (0..2)
                .map(|_| {
                    let l = l.clone();
                    thread::spawn(move || l.w.count_success($max, |_| l.sem.give(1)))
                })
                .collect();
            l.w.count_success($max, |_| l.sem.give(1));
            for t in ts {
                t.join().unwrap();
            }
            assert_eq!(l.w.limit(), 3, "slow start must stop at its bound");
            assert_eq!(
                l.sem.raw_available() as isize - l.sem.debt() as isize,
                3,
                "permits do not match the limit"
            );
        }
    };
}

/// Slow start against the first decrease: limit 4 (1..=8), one thread
/// counts two utilized successes while another reports a throttle from
/// epoch 0. The permits must equal the limit, and slow start is over.
macro_rules! aimd_slow_start_vs_shrink {
    ($v:ident) => {
        || {
            use m::$v::elastic::ElasticSemaphore;
            use m::$v::window::Window;
            struct Lim {
                w: Window,
                sem: ElasticSemaphore,
            }
            let l = Arc::new(Lim {
                w: Window::with_slow_start(4, usize::MAX),
                sem: ElasticSemaphore::new(4),
            });
            let a = {
                let l = l.clone();
                thread::spawn(move || {
                    for _ in 0..2 {
                        l.w.count_success(8, |_| l.sem.give(1));
                    }
                })
            };
            let won = l.w.decrease(0, 0.5, 1, |from, to| l.sem.take(from - to));
            a.join().unwrap();
            assert!(won, "the only decrease of epoch 0");
            assert!(!l.w.in_slow_start(), "the first decrease ends slow start");
            let limit = l.w.limit();
            // At most 3: both slow-start steps before the decrease (6 -> 3),
            // or the decrease first (4 -> 2) then one step (additive, or
            // one stale slow-start step that read epoch 0 before it).
            // Slow start after the decrease would reach 4.
            assert!((1..=3).contains(&limit), "limit {limit}");
            assert_eq!(
                l.sem.raw_available() as isize - l.sem.debt() as isize,
                limit as isize,
                "permits do not match the limit"
            );
        }
    };
}

#[test]
fn aimd_slow_start_capped_base() {
    model(aimd_slow_start_capped!(base, usize::MAX, 3));
    model(aimd_slow_start_capped!(base, 3, 10));
}

#[test]
fn aimd_slow_start_vs_shrink_base() {
    model(aimd_slow_start_vs_shrink!(base));
}

#[test]
fn aimd_grow_vs_shrink_base() {
    model(aimd_grow_vs_shrink!(base));
}

#[test]
fn aimd_one_decrease_per_epoch_base() {
    model(aimd_one_decrease_per_epoch!(base));
}

#[test]
fn aimd_one_increase_per_window_base() {
    model(aimd_one_increase_per_window!(base));
}

#[test]
fn aimd_mutants_are_caught() {
    expect_caught("aimd_lost_update", || {
        model(aimd_grow_vs_shrink!(aimd_lost_update))
    });
    expect_caught("aimd_double_grow", || {
        model(aimd_one_increase_per_window!(aimd_double_grow))
    });
    expect_caught("aimd_epoch_ignored", || {
        model(aimd_one_decrease_per_epoch!(aimd_epoch_ignored))
    });
    expect_caught("aimd_slow_start_uncapped", || {
        model(aimd_slow_start_capped!(
            aimd_slow_start_uncapped,
            usize::MAX,
            3
        ))
    });
    expect_caught("aimd_slow_start_uncapped", || {
        model(aimd_slow_start_capped!(aimd_slow_start_uncapped, 3, 10))
    });
    expect_caught("aimd_slow_start_past_threshold", || {
        model(aimd_slow_start_capped!(
            aimd_slow_start_past_threshold,
            3,
            10
        ))
    });
    expect_caught("aimd_slow_start_forever", || {
        model(aimd_slow_start_vs_shrink!(aimd_slow_start_forever))
    });
}

// ---------------------------------------------------------------------------
// Memory budget (synchronous paths)
// ---------------------------------------------------------------------------

/// Two resizes at once (4 -> 2 and 4 -> 6): the capacity ends at one of
/// them and the semaphore holds exactly that many permits.
macro_rules! budget_resize_vs_resize {
    ($v:ident) => {
        || {
            use m::$v::budget::BudgetCore;
            let b = Arc::new(BudgetCore::new(4));
            let a = {
                let b = b.clone();
                thread::spawn(move || b.resize(2))
            };
            b.resize(6);
            a.join().unwrap();
            let cap = b.capacity();
            assert!(cap == 2 || cap == 6, "capacity {cap}");
            assert_eq!(
                b.raw_available() as isize - b.debt() as isize,
                cap as isize,
                "permits do not match the capacity"
            );
            assert_eq!(b.in_use(), 0);
        }
    };
}

/// A shrink while one thread acquires and releases speculatively and
/// another over-commits: once everything is released, nothing is in use
/// and the full new capacity is available (to the next acquisition, which
/// repays any debt left behind).
macro_rules! budget_resize_vs_users {
    ($v:ident) => {
        || {
            use m::$v::budget::BudgetCore;
            let b = Arc::new(BudgetCore::new(4));
            let a = {
                let b = b.clone();
                thread::spawn(move || {
                    if let Some(n) = b.try_acquire(3) {
                        b.release(n);
                    }
                })
            };
            let f = {
                let b = b.clone();
                thread::spawn(move || {
                    b.force_acquire(2);
                    b.release(2);
                })
            };
            b.resize(2);
            a.join().unwrap();
            f.join().unwrap();
            // Debt may coexist with raw permits here: a release can repay
            // (nothing yet) between the resize's forget and its debt
            // increment. The counts stay exact and the next acquisition
            // reconciles (docs/dst/concurrency.md, "observations").
            assert_eq!(
                b.raw_available() as isize - b.debt() as isize,
                2,
                "permits do not match the capacity"
            );
            assert_eq!((b.capacity(), b.in_use(), b.available()), (2, 0, 2));
            assert_eq!(b.try_acquire(2), Some(2), "reconcile repays the debt");
            assert_eq!(b.debt(), 0);
            b.release(2);
        }
    };
}

#[test]
fn budget_resize_vs_resize_base() {
    model(budget_resize_vs_resize!(base));
}

#[test]
fn budget_resize_vs_users_base() {
    model(budget_resize_vs_users!(base));
}

#[test]
fn budget_mutants_are_caught() {
    expect_caught("resize_race", || {
        model(budget_resize_vs_resize!(resize_race))
    });
    expect_caught("budget_underflow", || {
        model(budget_resize_vs_users!(budget_underflow))
    });
    expect_caught("resize_store_unlocked", || {
        model(budget_resize_vs_resize!(resize_store_unlocked))
    });
}

// ---------------------------------------------------------------------------
// The ready queue of `fsfast_core::stream::FuturesUnordered`
// ---------------------------------------------------------------------------

/// The task that polls the set. A std atomic: it is the observer and not
/// part of the model. It is asked, not waited for, because loom aborts the
/// process on a deadlock and a mutant could not be reported as caught.
struct Task(std::sync::atomic::AtomicBool);

impl std::task::Wake for Task {
    fn wake(self: std::sync::Arc<Self>) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

/// One future that waits for two threads. Each makes its part visible with a
/// relaxed store and wakes. `Waker::wake` promises a poll that begins after
/// the wake-up and sees what came before it, also when two wake-ups become
/// one poll. The loop is `FuturesUnordered::poll_next` with an executor.
macro_rules! ready_two_wakers {
    ($v:ident) => {
        || {
            use loom::sync::atomic::{AtomicBool, Ordering};
            use m::$v::stream_ready::{Node, ReadyQueue};
            use std::collections::VecDeque;
            use std::sync::Arc as StdArc;

            let task = StdArc::new(Task(false.into()));
            let parent = Waker::from(task.clone());
            let queue = StdArc::new(ReadyQueue::new());
            let node = StdArc::new(Node::new(queue.clone(), 0, 1));
            let parts = [(); 2].map(|()| Arc::new(AtomicBool::new(false)));
            // The first poll of the future gave its waker away.
            let threads = parts.clone().map(|part| {
                let waker = Waker::from(node.clone());
                thread::spawn(move || {
                    part.store(true, Ordering::Relaxed);
                    waker.wake();
                })
            });
            let mut local: VecDeque<m::$v::stream_ready::Entry> = VecDeque::new();
            // Poll until the future is done (`true`) or the task sleeps.
            let mut run = |begin: bool| {
                if begin {
                    node.begin_poll();
                    if parts.iter().all(|p| p.load(Ordering::Relaxed)) {
                        return true;
                    }
                }
                loop {
                    if let Some(entry) = local.pop_front() {
                        assert_eq!((entry.slot, entry.key), (0, 1));
                        node.begin_poll();
                        if parts.iter().all(|p| p.load(Ordering::Relaxed)) {
                            return true;
                        }
                    } else if queue.park(&parent, &mut local) {
                        return false;
                    }
                }
            };
            let mut done = run(true);
            for t in threads {
                t.join().unwrap();
            }
            while !done {
                let woken = task.0.swap(false, std::sync::atomic::Ordering::SeqCst);
                assert!(woken, "a wake-up was lost: the task sleeps for ever");
                done = run(false);
            }
        }
    };
}

/// A future completes while another thread wakes it. `FuturesUnordered`
/// gives the node to the next future if `retire` says that no entry is left,
/// so none may turn up afterwards.
macro_rules! ready_retire_vs_wake {
    ($v:ident) => {
        || {
            use m::$v::stream_ready::{Node, ReadyQueue};
            use std::collections::VecDeque;
            use std::sync::Arc as StdArc;

            let queue = StdArc::new(ReadyQueue::new());
            let node = StdArc::new(Node::new(queue.clone(), 0, 1));
            let waker = Waker::from(node.clone());
            let other = thread::spawn(move || {
                waker.wake_by_ref();
                waker.wake();
            });
            let entry_left = node.retire();
            other.join().unwrap();
            let mut local = VecDeque::new();
            queue.drain_into(&mut local);
            assert_eq!(local.len(), usize::from(entry_left));
        }
    };
}

#[test]
fn ready_two_wakers_base() {
    model(ready_two_wakers!(base));
}

#[test]
fn ready_retire_vs_wake_base() {
    model(ready_retire_vs_wake!(base));
}

#[test]
fn ready_mutants_are_caught() {
    expect_caught("ready_park_races", || {
        model(ready_two_wakers!(ready_park_races))
    });
    expect_caught("ready_begin_store", || {
        model(ready_two_wakers!(ready_begin_store))
    });
    expect_caught("ready_begin_late", || {
        model(ready_two_wakers!(ready_begin_late))
    });
    expect_caught("ready_retire_reads", || {
        model(ready_retire_vs_wake!(ready_retire_reads))
    });
}
