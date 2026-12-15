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

/// "A grant never overtakes outstanding debt" (REV-GAP-2 of the
/// p1-concurrency review): an acquirer is admitted only while the permits
/// held stay within the capacity.
///
/// Set up sequentially, so the capacity is fixed before anything runs
/// concurrently: capacity 3, two permits held, a waiter `W` for 2 with a
/// partial grant of 1, a waiter `A` for 1 queued behind it, then a shrink
/// by 2 (capacity 1; nothing is free to forget, so all of it is debt).
/// Then, concurrently, the holder releases its two permits one by one
/// while `W` is cancelled: its partial grant bypasses `give` and goes to
/// `A` while debt may still be outstanding (the path the module docs of
/// `elastic.rs` describe). `A` must repay the debt with that grant and
/// queue again; when it is admitted, the permits held (a ghost count,
/// raised right after a grant and lowered right before a `give`, so it
/// never exceeds the true count) must be at most the capacity.
///
/// Why the bound is exact for the production code: `A` is admitted only
/// when its repay finds no debt, and with no debt the semaphore holds
/// `capacity - held` (minus permits in transit); no shrink runs after the
/// setup, so the bound cannot be lowered under `A`. The end-state checks
/// of the other scenarios cannot see an overtaking acquirer: the debt is
/// still repaid later and the counts end exact.
macro_rules! elastic_no_overtake {
    ($v:ident) => {
        || {
            use m::$v::elastic::ElasticSemaphore;
            use futures::FutureExt as _;
            const CAP: usize = 1;
            block_on(async {
                let s = Arc::new(ElasticSemaphore::new(3));
                let held = Arc::new(AtomicUsize::new(0));
                assert!(s.try_acquire(2));
                held.store(2, Ordering::SeqCst);
                let mut w = Box::pin(s.acquire(2));
                assert!(w.as_mut().now_or_never().is_none(), "W waits");
                let mut a = Box::pin(s.acquire(1));
                assert!(a.as_mut().now_or_never().is_none(), "A waits behind W");
                s.take(2);
                assert_eq!((s.raw_available(), s.debt()), (0, 2));
                let holder = {
                    let (s, held) = (s.clone(), held.clone());
                    spawn(async move {
                        for _ in 0..2 {
                            yield_now().await;
                            held.fetch_sub(1, Ordering::SeqCst);
                            s.give(1);
                        }
                    })
                };
                yield_now().await;
                drop(w); // W cancelled: its partial grant goes on to A
                a.await;
                let now = held.fetch_add(1, Ordering::SeqCst) + 1;
                assert!(
                    now <= CAP,
                    "acquirer admitted with {now} permits held on a capacity of {CAP} (overtook the debt)"
                );
                held.fetch_sub(1, Ordering::SeqCst);
                s.give(1);
                holder.await.expect("holder");
                assert_eq!((s.raw_available(), s.debt()), (CAP, 0));
            })
        }
    };
}

#[test]
fn elastic_no_overtake_base() {
    check(elastic_no_overtake!(base));
}

#[test]
fn elastic_catches_overtake() {
    hunt("elastic_overtake", elastic_no_overtake!(elastic_overtake));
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

#[test]
fn budget_catches_no_reclamp() {
    hunt("budget_no_reclamp", budget_resize_wait!(budget_no_reclamp));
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

/// `set_limit` (the autotuner's way to move the limit) against concurrent
/// growth and decreases: three tasks, one of which moves the limit up and
/// down, the others run requests that succeed or throttle. `set_limit`'s
/// permit callbacks run exactly where its CAS succeeded, so at the end
/// granted plus available permits equal the limit, and the limit never
/// passes the maximum.
macro_rules! aimd_set_limit {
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
                    w: Window::new(3),
                    sem: ElasticSemaphore::new(3),
                    in_flight: AtomicUsize::new(0),
                });
                let tuner = {
                    let l = l.clone();
                    spawn(async move {
                        for target in [6usize, 2, 5] {
                            let got =
                                l.w.set_limit(target, 1, MAX, |d| l.sem.give(d), |d| l.sem.take(d));
                            assert!((1..=MAX).contains(&got), "set_limit returned {got}");
                            yield_now().await;
                        }
                    })
                };
                let mut tasks = vec![tuner];
                for t in 0..2usize {
                    let l = l.clone();
                    tasks.push(spawn(async move {
                        for i in 0..2usize {
                            l.sem.acquire(1).await;
                            let in_flight = l.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                            assert!(in_flight <= MAX, "{in_flight} in flight");
                            let epoch = l.w.epoch();
                            yield_now().await;
                            if (t + i) % 2 == 0 {
                                l.w.count_success(MAX, |_| l.sem.give(1));
                            } else {
                                l.w.decrease(epoch, 0.5, 1, |from, to| l.sem.take(from - to));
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
fn aimd_set_limit_keeps_permits_in_step() {
    check(aimd_set_limit!(base));
}

#[test]
fn aimd_set_limit_catches_lost_update() {
    hunt(
        "aimd_set_limit_lost_update",
        aimd_set_limit!(aimd_set_limit_lost_update),
    );
}

/// Admission within the limit at acquisition (the review's gap: the
/// scenario above only checks `in_flight <= MAX`). The same permit
/// protocol, plus requests cancelled while they wait for a permit (a
/// dropped `AimdLimiter::acquire`), whose grant bypasses `give`.
///
/// Checked at every admission: `in_flight <= limit`, unless a decrease ran
/// (or was running) at any time since the request began to wait. Each
/// decrease (its CAS and its `take`) is bracketed by a count of decreases
/// running and a count of decreases started; the check is skipped when one
/// was running at the start or at the check, or one started in between.
/// (A single odd/even generation is not enough: two overlapping decreases
/// leave it even while both run, and the started count must be read
/// before the running count. The first versions of this scenario had both
/// false positives; shuttle found them within 20,000 schedules.) This is exact for the production code: without a
/// concurrent decrease, the limit only grew while the request waited; the
/// elastic semaphore admits only when no debt is outstanding, so the
/// permits held then are at most the limit; `in_flight` is raised after a
/// grant and lowered before the `give`, so it never exceeds the permits
/// held. A decrease *during* the wait may legitimately leave more requests
/// in flight than the new limit (they drain), so those admissions are not
/// judged. End: as above.
macro_rules! aimd_admission {
    ($v:ident) => {
        aimd_admission!($v, 0)
    };
    ($v:ident, $slow_start_until:expr) => {
        || {
            use m::$v::elastic::ElasticSemaphore;
            use m::$v::window::Window;
            struct Lim {
                w: Window,
                sem: ElasticSemaphore,
                in_flight: AtomicUsize,
                /// Decreases running now.
                shrinking: AtomicUsize,
                /// Decreases started so far.
                shrinks: AtomicUsize,
            }
            const MAX: usize = 6;
            impl Lim {
                async fn admit(&self) {
                    // Started count first: a decrease that starts after
                    // this read changes it; one that is running at the
                    // next read is seen there; one that ends in between
                    // had all its effects before the wait began.
                    let g0 = self.shrinks.load(Ordering::SeqCst);
                    let quiet = self.shrinking.load(Ordering::SeqCst) == 0;
                    self.sem.acquire(1).await;
                    let in_flight = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                    let limit = self.w.limit();
                    if quiet
                        && self.shrinks.load(Ordering::SeqCst) == g0
                        && self.shrinking.load(Ordering::SeqCst) == 0
                    {
                        assert!(
                            in_flight <= limit,
                            "admitted with {in_flight} in flight at limit {limit} (no decrease since the request began to wait)"
                        );
                    }
                }
                fn throttle(&self, epoch: u64) {
                    self.shrinking.fetch_add(1, Ordering::SeqCst);
                    self.shrinks.fetch_add(1, Ordering::SeqCst);
                    self.w
                        .decrease(epoch, 0.5, 1, |from, to| self.sem.take(from - to));
                    self.shrinking.fetch_sub(1, Ordering::SeqCst);
                }
                fn done(&self) {
                    self.in_flight.fetch_sub(1, Ordering::SeqCst);
                    self.sem.give(1);
                }
            }
            block_on(async {
                let l = Arc::new(Lim {
                    w: Window::with_slow_start(3, $slow_start_until),
                    sem: ElasticSemaphore::new(3),
                    in_flight: AtomicUsize::new(0),
                    shrinking: AtomicUsize::new(0),
                    shrinks: AtomicUsize::new(0),
                });
                let mut tasks = Vec::new();
                for t in 0..3usize {
                    let l = l.clone();
                    tasks.push(spawn(async move {
                        for i in 0..3usize {
                            l.admit().await;
                            let epoch = l.w.epoch();
                            let utilized = l.in_flight.load(Ordering::SeqCst) * 2 >= l.w.limit();
                            yield_now().await;
                            if (t + i) % 3 == 0 {
                                l.throttle(epoch);
                            } else if utilized {
                                l.w.count_success(MAX, |_| l.sem.give(1));
                            }
                            l.done();
                        }
                    }));
                }
                {
                    let l = l.clone();
                    tasks.push(spawn(async move {
                        for _ in 0..4 {
                            let admit = pin!(l.admit());
                            let cancel = pin!(async {
                                yield_now().await;
                                yield_now().await;
                            });
                            if let Either::Left(((), _)) = select(admit, cancel).await {
                                l.done();
                            }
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
            })
        }
    };
}

#[test]
fn aimd_admission_base() {
    check(aimd_admission!(base));
}

#[test]
fn aimd_admission_catches_overtake() {
    hunt("elastic_overtake", aimd_admission!(elastic_overtake));
}

/// The same admission check with slow start (one permit per counted
/// success until the first throttle): faster growth must not admit beyond
/// the limit or leave permits out of step with it, and the limit stays
/// within `1..=MAX`. (The scenario throttles every third request, so slow
/// start ends early and rarely races at the cap: the cap itself is loom's
/// `aimd_slow_start_capped`, which catches `aimd_slow_start_uncapped`.)
#[test]
fn aimd_admission_slow_start_base() {
    check(aimd_admission!(base, usize::MAX));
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
/// plus a reader-like task that takes speculative bytes when free.
/// Checked: never more than `concurrency` parts of one upload in flight;
/// an upload over-commits only with none of its own parts running and so
/// holds at most one over-committed part at a time (the review's
/// "`reserve_step` over-commit bound"); no deadlock; the whole budget free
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
                // Parts of this upload holding over-committed bytes.
                let forced = Arc::new(AtomicUsize::new(0));
                let mut in_flight: Vec<shuttle::future::JoinHandle<()>> = Vec::new();
                for _part in 0..3 {
                    while must_wait_for_slot(in_flight.len(), CONCURRENCY) {
                        let (r, _, rest) = select_all(in_flight).await;
                        r.expect("part");
                        in_flight = rest;
                    }
                    let mut over = false;
                    let held = loop {
                        let now = b.try_acquire(PART);
                        match reserve_step(now.is_some(), in_flight.len()) {
                            Reserve::Got => break now.expect("acquired"),
                            Reserve::Force => {
                                // The over-commit bound (sm/upload.rs): only
                                // with nothing of this upload in flight, so
                                // at most one forced part per upload.
                                let running = live.load(Ordering::SeqCst);
                                assert_eq!(
                                    running, 0,
                                    "over-commit with {running} own parts in flight"
                                );
                                let f = forced.fetch_add(1, Ordering::SeqCst) + 1;
                                assert!(f <= 1, "{f} over-committed parts of one upload");
                                over = true;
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
                    let (b2, live2, forced2) = (b.clone(), live.clone(), forced.clone());
                    in_flight.push(spawn(async move {
                        let now = live2.fetch_add(1, Ordering::SeqCst) + 1;
                        assert!(now <= CONCURRENCY, "{now} parts of one upload in flight");
                        // A part takes a while (a few scheduling points),
                        // so the next one is usually dispatched meanwhile.
                        for _ in 0..3 {
                            yield_now().await;
                        }
                        live2.fetch_sub(1, Ordering::SeqCst);
                        if over {
                            forced2.fetch_sub(1, Ordering::SeqCst);
                        }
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

#[test]
fn upload_catches_force_with_part_in_flight() {
    hunt("upload_force_busy", upload_scenario!(upload_force_busy));
}
