//! shuttle models (randomised and PCT schedules, replayable) of the async
//! paths around the engine's state machines: the elastic semaphore's wait
//! with cancellation, the memory budget's resize-aware wait (where a lost
//! wake-up would hang a waiter), the AIMD limiter's permit protocol and the
//! part uploader's scheduling over a shared budget.
//!
//! Each scenario runs against the production sources (`base`, must pass
//! `FSFAST_SHUTTLE_ITERS` random and as many PCT schedules) and against
//! the mutants it is meant to catch (must fail within
//! `FSFAST_SHUTTLE_MUTANT_ITERS` schedules of each scheduler).
//! docs/dst/concurrency.md has the table.
//!
//! shuttle has no model of tokio's time (Phase 0 spike 2), so no scenario
//! sleeps: the "work" of a request or a part is a few `yield_now`s, which
//! shuttle may interleave anywhere.

use std::pin::pin;
use std::sync::Arc;

use fsfast_models::under_shuttle as m;
use fsfast_models::{budget, expect_caught};
use futures::future::{Either, select, select_all};
use shuttle::future::{block_on, spawn, yield_now};
use shuttle::sync::atomic::{AtomicUsize, Ordering};

/// The unmutated sources must pass every schedule.
fn check(f: impl Fn() + Send + Sync + 'static) {
    let f = Arc::new(f);
    let g = f.clone();
    shuttle::check_random(move || f(), budget::shuttle_iters());
    shuttle::check_pct(move || g(), budget::shuttle_iters(), 3);
}

/// A mutant must fail some schedule (random first, then PCT at depth 3).
/// Prints how many schedules it took (shown with `--nocapture`).
fn hunt(mutant: &str, f: impl Fn() + Send + Sync + 'static) {
    let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let f = Arc::new(f);
    let msg = {
        let (f, g, r1, r2) = (f.clone(), f.clone(), runs.clone(), runs.clone());
        expect_caught(mutant, move || {
            shuttle::check_random(
                move || {
                    r1.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    f()
                },
                budget::shuttle_mutant_iters(),
            );
            shuttle::check_pct(
                move || {
                    r2.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    g()
                },
                budget::shuttle_mutant_iters(),
                3,
            );
        })
    };
    let first_line = msg.lines().next().unwrap_or_default();
    eprintln!(
        "shuttle: mutant `{mutant}` caught at schedule {}: {first_line}",
        runs.load(std::sync::atomic::Ordering::Relaxed)
    );
}

// ---------------------------------------------------------------------------
// Elastic semaphore (the Phase 0 spike scenario, now on generated sources)
// ---------------------------------------------------------------------------

/// Capacity 4: two holders (3 and 2 permits, so one waits), a speculative
/// `try_acquire`, a waiter for all 4 cancelled after two yields (its partial
/// grant bypasses `give`), and a shrink by 2 later grown by 1. End: the
/// invariant with nothing held, and nobody stuck (shuttle reports a
/// deadlock otherwise).
macro_rules! elastic_scenario {
    ($v:ident) => {
        || {
            use m::$v::elastic::ElasticSemaphore;
            block_on(async {
                let s = Arc::new(ElasticSemaphore::new(4));
                let mut tasks = Vec::new();
                for n in [3u32, 2] {
                    let s = s.clone();
                    tasks.push(spawn(async move {
                        s.acquire(n).await;
                        yield_now().await;
                        s.give(n as usize);
                    }));
                }
                {
                    let s = s.clone();
                    tasks.push(spawn(async move {
                        // Two permits: with one, a grant that meets new
                        // debt is repaid in full and nothing is left over.
                        if s.try_acquire(2) {
                            s.give(2);
                        }
                    }));
                }
                {
                    let s = s.clone();
                    tasks.push(spawn(async move {
                        let acq = pin!(s.acquire(4));
                        let cancel = pin!(async {
                            yield_now().await;
                            yield_now().await;
                        });
                        if let Either::Left(((), _)) = select(acq, cancel).await {
                            s.give(4);
                        }
                    }));
                }
                {
                    let s = s.clone();
                    tasks.push(spawn(async move {
                        s.take(2);
                        yield_now().await;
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
                    "permits lost or created (raw {}, debt {})",
                    s.raw_available(),
                    s.debt()
                );
                assert_eq!(s.available(), capacity as usize);
            })
        }
    };
}

#[test]
fn elastic_base() {
    check(elastic_scenario!(base));
}

#[test]
fn elastic_catches_permit_leak() {
    hunt("permit_leak", elastic_scenario!(permit_leak));
}

#[test]
fn elastic_catches_double_release() {
    hunt("double_release", elastic_scenario!(double_release));
}

#[test]
fn elastic_catches_budget_underflow() {
    hunt("budget_underflow", elastic_scenario!(budget_underflow));
}

// ---------------------------------------------------------------------------
// Memory budget: resize-aware wait
// ---------------------------------------------------------------------------

/// Capacity 4. A holder takes 2; a waiter asks for 4 (it waits, holding a
/// partial grant); a resize shrinks the budget to 2. The waiter must
/// re-clamp to 2 and be served once the holder releases. A lost wake-up
/// leaves it waiting for 4 permits of a 2-permit budget forever (a
/// deadlock to shuttle). End: capacity 2, all of it available.
macro_rules! budget_resize_wait {
    ($v:ident) => {
        || {
            use m::$v::budget::BudgetCore;
            block_on(async {
                let b = Arc::new(BudgetCore::new(4));
                let holder = {
                    let b = b.clone();
                    spawn(async move {
                        if let Some(n) = b.try_acquire(2) {
                            yield_now().await;
                            yield_now().await;
                            b.release(n);
                        }
                    })
                };
                let waiter = {
                    let b = b.clone();
                    spawn(async move {
                        let n = b.acquire(4).await;
                        assert!(n == 2 || n == 4, "granted {n}");
                        yield_now().await;
                        b.release(n);
                    })
                };
                let resizer = {
                    let b = b.clone();
                    spawn(async move {
                        yield_now().await;
                        b.resize(2);
                    })
                };
                for t in [holder, waiter, resizer] {
                    t.await.expect("task");
                }
                assert_eq!(b.capacity(), 2);
                assert_eq!((b.in_use(), b.available()), (0, 2));
            })
        }
    };
}

/// Growing while a waiter for more than the old capacity waits: the
/// waiter's clamp rises with the capacity and it is served.
macro_rules! budget_grow_wait {
    ($v:ident) => {
        || {
            use m::$v::budget::BudgetCore;
            block_on(async {
                let b = Arc::new(BudgetCore::new(2));
                let waiter = {
                    let b = b.clone();
                    spawn(async move {
                        let n = b.acquire(3).await;
                        b.release(n);
                        n
                    })
                };
                let other = {
                    let b = b.clone();
                    spawn(async move {
                        let n = b.acquire(2).await;
                        yield_now().await;
                        b.release(n);
                    })
                };
                yield_now().await;
                b.resize(3);
                let got = waiter.await.expect("waiter");
                other.await.expect("other");
                assert!(got == 2 || got == 3, "granted {got}");
                assert_eq!((b.capacity(), b.in_use(), b.available()), (3, 0, 3));
            })
        }
    };
}

#[test]
fn budget_resize_wait_base() {
    check(budget_resize_wait!(base));
}

#[test]
fn budget_grow_wait_base() {
    check(budget_grow_wait!(base));
}

#[test]
fn budget_catches_lost_wakeup_resize() {
    hunt(
        "lost_wakeup_resize",
        budget_resize_wait!(lost_wakeup_resize),
    );
}

#[test]
fn budget_catches_lost_wakeup_arm() {
    hunt("lost_wakeup_arm", budget_resize_wait!(lost_wakeup_arm));
}

// `budget_underflow` is not hunted here: this scenario reached it only
// after ~20,000 schedules, too close to the budget to be reliable. loom
// catches it every time (tests/loom_models.rs), and the elastic scenario
// above at the first schedule.

// ---------------------------------------------------------------------------
// AIMD limiter protocol
// ---------------------------------------------------------------------------

/// The permit protocol of `aimd.rs` (`acquire` -> `permit()` -> report ->
/// `Drop`), restated over the generated window and elastic semaphore: a
/// permit is one elastic permit plus an in-flight count and the epoch at
/// acquisition; a success counts toward growth when at least half the
/// limit was in use at acquisition; a throttle decreases from its epoch;
/// the drop decrements in-flight and gives the permit back.
///
/// Three tasks, three requests each, a mix of successes and throttles,
/// limit 4 in 1..=6. Checked: never more permits in flight than the
/// highest limit allowed; at the end nothing in flight and exactly `limit`
/// permits free.
macro_rules! aimd_scenario {
    ($v:ident) => {
        || {
            use m::$v::elastic::ElasticSemaphore;
            use m::$v::window::Window;
            struct Lim {
                w: Window,
                sem: ElasticSemaphore,
                in_flight: AtomicUsize,
            }
            const MAX: usize = 6;
            block_on(async {
                let l = Arc::new(Lim {
                    w: Window::new(4),
                    sem: ElasticSemaphore::new(4),
                    in_flight: AtomicUsize::new(0),
                });
                let mut tasks = Vec::new();
                for t in 0..3usize {
                    let l = l.clone();
                    tasks.push(spawn(async move {
                        for i in 0..3usize {
                            l.sem.acquire(1).await;
                            let in_flight = l.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                            assert!(in_flight <= MAX, "{in_flight} in flight");
                            let epoch = l.w.epoch();
                            let utilized = in_flight * 2 >= l.w.limit();
                            yield_now().await;
                            if (t + i) % 3 == 0 {
                                l.w.decrease(epoch, 0.5, 1, |from, to| l.sem.take(from - to));
                            } else if utilized {
                                l.w.count_success(MAX, |_| l.sem.give(1));
                            }
                            l.in_flight.fetch_sub(1, Ordering::SeqCst);
                            l.sem.give(1);
                        }
                    }));
                }
                for t in tasks {
                    t.await.expect("task");
                }
                let limit = l.w.limit();
                assert!((1..=MAX).contains(&limit), "limit {limit}");
                assert_eq!(l.in_flight.load(Ordering::SeqCst), 0);
                assert_eq!(
                    l.sem.raw_available() as isize - l.sem.debt() as isize,
                    limit as isize,
                    "permits do not match the limit"
                );
                assert_eq!(l.sem.available(), limit);
            })
        }
    };
}

#[test]
fn aimd_base() {
    check(aimd_scenario!(base));
}

#[test]
fn aimd_catches_lost_update() {
    hunt("aimd_lost_update", aimd_scenario!(aimd_lost_update));
}

// ---------------------------------------------------------------------------
// Part uploader scheduling over a shared budget
// ---------------------------------------------------------------------------

/// The dispatch loop of `PartUploader` (`dispatch` + `reserve` +
/// `join_one`), restated over the generated policy functions
/// (`sm/upload.rs`) and budget: wait for a slot while
/// `must_wait_for_slot`; reserve the part's bytes per `reserve_step`
/// (non-waiting acquisition, over-commit with nothing in flight, else wait
/// for the budget or for one of our own parts, whichever first); spawn the
/// part, which holds its bytes until it finishes.
///
/// Two uploaders of three 2-byte parts each, concurrency 2, sharing a
/// 7-byte budget (12 bytes wanted at most: they contend, and one upload
/// alone could have all three parts in flight if the slot rule let it),
/// plus a reader-like task that takes speculative bytes when free. Checked: never more than `concurrency`
/// parts of one upload in flight, no deadlock, and the whole budget free
/// at the end.
macro_rules! upload_scenario {
    ($v:ident) => {
        || {
            use m::$v::budget::BudgetCore;
            use m::$v::upload::{Reserve, must_wait_for_slot, reserve_step};
            const CONCURRENCY: usize = 2;
            const PART: usize = 2;
            async fn uploader(b: Arc<BudgetCore>) {
                let live = Arc::new(AtomicUsize::new(0));
                let mut in_flight: Vec<shuttle::future::JoinHandle<()>> = Vec::new();
                for _part in 0..3 {
                    while must_wait_for_slot(in_flight.len(), CONCURRENCY) {
                        let (r, _, rest) = select_all(in_flight).await;
                        r.expect("part");
                        in_flight = rest;
                    }
                    let held = loop {
                        let now = b.try_acquire(PART);
                        match reserve_step(now.is_some(), in_flight.len()) {
                            Reserve::Got => break now.expect("acquired"),
                            Reserve::Force => {
                                b.force_acquire(PART);
                                break PART;
                            }
                            Reserve::Wait => {}
                        }
                        let parts = select_all(std::mem::take(&mut in_flight));
                        let acq = pin!(b.acquire(PART));
                        match select(parts, acq).await {
                            Either::Left(((r, _, rest), _)) => {
                                r.expect("part");
                                in_flight = rest;
                            }
                            Either::Right((n, parts)) => {
                                // The parts future was not finished: take
                                // the handles back.
                                in_flight = parts.into_inner();
                                break n;
                            }
                        }
                    };
                    let (b2, live2) = (b.clone(), live.clone());
                    in_flight.push(spawn(async move {
                        let now = live2.fetch_add(1, Ordering::SeqCst) + 1;
                        assert!(now <= CONCURRENCY, "{now} parts of one upload in flight");
                        // A part takes a while (a few scheduling points),
                        // so the next one is usually dispatched meanwhile.
                        for _ in 0..3 {
                            yield_now().await;
                        }
                        live2.fetch_sub(1, Ordering::SeqCst);
                        b2.release(held);
                    }));
                }
                for h in in_flight {
                    h.await.expect("part");
                }
            }
            block_on(async {
                let b = Arc::new(BudgetCore::new(7));
                let ups: Vec<_> = (0..2).map(|_| spawn(uploader(b.clone()))).collect();
                let reader = {
                    let b = b.clone();
                    spawn(async move {
                        for _ in 0..2 {
                            if let Some(n) = b.try_acquire(1) {
                                yield_now().await;
                                b.release(n);
                            }
                            yield_now().await;
                        }
                    })
                };
                for u in ups {
                    u.await.expect("uploader");
                }
                reader.await.expect("reader");
                assert_eq!((b.in_use(), b.available()), (0, 7));
            })
        }
    };
}

#[test]
fn upload_base() {
    check(upload_scenario!(base));
}

#[test]
fn upload_catches_slot_overrun() {
    hunt("upload_slot", upload_scenario!(upload_slot));
}
