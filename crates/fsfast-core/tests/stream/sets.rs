//! Properties of the sets that the comparison does not state.

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use fsfast_core::stream::{FuturesOrdered, FuturesUnordered, Stream, StreamExt, block_on};

use crate::harness::{Event, Script, Step, Task, World};

fn wait() -> Script {
    Script {
        steps: vec![Step {
            keep: true,
            ..Step::default()
        }],
        ..Script::default()
    }
}

fn wait_times(n: usize) -> Script {
    let step = wait().steps.remove(0);
    Script {
        steps: vec![step; n],
        ..Script::default()
    }
}

fn poll<S: Stream + Unpin>(s: &mut S, waker: &Waker) -> Poll<Option<S::Item>> {
    Pin::new(s).poll_next(&mut Context::from_waker(waker))
}

// spec: none
// std, core/src/future/future.rs, `Future::poll`: poll "should only be called
// when the future indicates that it is ready to make progress (by calling
// `wake()`)"; futures "are more like `epoll(4)`".
#[test]
fn polls_are_proportional_to_wakes_and_not_to_the_number_of_futures() {
    const FUTURES: usize = 1_000;
    const WAKES: usize = 5;
    let world = World::default();
    let mut set = FuturesUnordered::new();
    for _ in 0..FUTURES {
        set.push(world.future(wait_times(WAKES + 1)));
    }
    let (task, waker) = Task::new();
    // Every future once. The set gives way after as many polls as it has
    // futures, so it says that it is not finished looking.
    assert!(poll(&mut set, &waker).is_pending());
    assert_eq!(world.polls(), FUTURES);
    assert!(poll(&mut set, &waker).is_pending());
    assert_eq!(world.polls(), FUTURES, "nobody was woken");

    // One at a time: one poll each, however many futures there are.
    for round in 1..=WAKES {
        for id in 0..FUTURES {
            task.reset();
            world.wake(id);
            assert_eq!(task.wakes(), 1);
            assert!(poll(&mut set, &waker).is_pending());
        }
        assert_eq!(world.polls(), FUTURES * (round + 1));
    }
    assert_eq!(set.len(), FUTURES);
}

// spec: none
// std, core/src/task/wake.rs, `Waker::wake`: "multiple wake-ups may be
// coalesced into a single `poll()` invocation by the executor".
#[test]
fn wakes_before_a_poll_are_one_poll_and_wake_the_task_once() {
    let world = World::default();
    let mut set = FuturesUnordered::new();
    (0..3).for_each(|_| set.push(world.future(wait_times(9))));
    let (task, waker) = Task::new();
    assert!(poll(&mut set, &waker).is_pending());
    assert!(poll(&mut set, &waker).is_pending());
    let before = world.polls();
    task.reset();
    for _ in 0..10 {
        world.wake(1);
        world.wake(2);
    }
    assert_eq!(task.wakes(), 1);
    assert!(poll(&mut set, &waker).is_pending());
    assert_eq!(world.polls(), before + 2);
}

// spec: none
// Fairness, futures-util 0.3.34 src/stream/futures_unordered/mod.rs: a set
// whose futures always wake themselves returns to the executor.
#[test]
fn busy_futures_do_not_keep_the_thread() {
    for futures in [1, 2, 3, 100] {
        let world = World::default();
        let mut set = FuturesUnordered::new();
        for _ in 0..futures {
            set.push(world.future(Script {
                steps: vec![
                    Step {
                        wake_self: 1,
                        ..Step::default()
                    };
                    1_000
                ],
                ..Script::default()
            }));
        }
        let (task, waker) = Task::new();
        assert!(poll(&mut set, &waker).is_pending());
        assert_eq!(world.polls(), futures.min(2));
        assert!(task.wakes() > 0, "it must be polled again");
    }
}

// spec: none
// The same with tokio's cooperative budget (tokio 1.54, src/task/coop/mod.rs):
// when it is used up, a ready tokio resource returns `Pending` and wakes
// itself. The set must then return, or it would spin with an empty budget.
#[tokio::test]
async fn a_used_up_budget_goes_back_to_tokio() {
    const ITEMS: usize = 5_000;
    let mut set = FuturesUnordered::new();
    for _ in 0..4 {
        let (tx, mut rx) = tokio::sync::mpsc::channel(ITEMS);
        (0..ITEMS).for_each(|i| tx.try_send(i).unwrap());
        drop(tx);
        set.push(async move {
            let mut n = 0;
            while rx.recv().await.is_some() {
                n += 1;
            }
            n
        });
    }
    let ticks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let ticker = tokio::spawn({
        let ticks = ticks.clone();
        async move {
            loop {
                ticks.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                tokio::task::yield_now().await;
            }
        }
    });
    let mut total = 0;
    while let Some(n) = set.next().await {
        total += n;
    }
    ticker.abort();
    assert_eq!(total, 4 * ITEMS);
    // The budget is 128 operations, so another task had its turn about
    // 20,000 / 128 = 156 times.
    let ticks = ticks.load(std::sync::atomic::Ordering::Relaxed);
    assert!(ticks >= 100, "the other task ran {ticks} times");
}

// spec: none
// Documented on `FuturesUnordered`: cancelling is dropping, and it is
// complete when it returns, wherever each future was.
#[test]
fn dropping_a_set_drops_every_future_at_once() {
    let world = World::default();
    let mut set = FuturesUnordered::new();
    (0..20).for_each(|_| set.push(world.future(wait())));
    let (_task, waker) = Task::new();
    // Some never polled, some waiting, some woken, one done.
    world.log(Event::Pending);
    assert!(poll(&mut set, &waker).is_pending());
    (0..5).for_each(|id| world.wake(id));
    assert_eq!(poll(&mut set, &waker), Poll::Ready(Some(0)));
    (0..5).for_each(|_| set.push(world.future(wait())));
    assert_eq!(world.alive(), 24);
    drop(set);
    assert_eq!(world.alive(), 0);
    // Wakers outlive it.
    (0..25).for_each(|id| world.wake(id));
}

// spec: none
// std, alloc/src/task.rs: wakers are `Arc`s that anybody may keep. A set
// that is gone must not keep its task (and all it owns) alive through them.
#[test]
fn a_kept_waker_does_not_keep_the_task() {
    let world = World::default();
    let mut set = FuturesUnordered::new();
    set.push(world.future(wait_times(2)));
    let (task, waker) = Task::new();
    assert!(poll(&mut set, &waker).is_pending());
    assert!(poll(&mut set, &waker).is_pending());
    drop(waker);
    assert_eq!(Arc::strong_count(&task), 2, "the set holds the waker");
    drop(set);
    assert_eq!(Arc::strong_count(&task), 1);
    task.reset();
    world.wake(0);
    assert_eq!(task.wakes(), 0);
}

// spec: none
// A panic of one future (std says nothing about it; futures-util 0.3.34
// drops that future and keeps the set usable) must not lose the outputs of
// the others. The futures crate's `FuturesOrdered` does lose them: it waits
// for the missing number, then reports the end.
#[test]
fn a_panic_does_not_lose_the_outputs_of_the_others() {
    let world = World::default();
    let mut set = FuturesOrdered::new();
    set.push_back(world.future(Script::default()));
    set.push_back(world.future(Script {
        steps: vec![Step {
            panic: true,
            ..Step::default()
        }],
        ..Script::default()
    }));
    set.push_back(world.future(Script::default()));
    let (_task, waker) = Task::new();
    assert_eq!(poll(&mut set, &waker), Poll::Ready(Some(0)));
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = poll(&mut set, &waker);
    }));
    assert!(panicked.is_err());
    assert_eq!(world.alive(), 1);
    assert_eq!(poll(&mut set, &waker), Poll::Ready(Some(2)));
    assert_eq!(poll(&mut set, &waker), Poll::Ready(None));
    set.push_back(world.future(Script::default()));
    assert_eq!(poll(&mut set, &waker), Poll::Ready(Some(3)));
    assert!(set.is_empty());
}

// spec: none
// std, core/src/task/wake.rs: "a waker may be invoked from any thread,
// including ones not in any way managed by the executor".
#[test]
fn wakes_from_other_threads_are_never_lost() {
    use tokio::sync::oneshot;
    const ROUNDS: usize = 200;
    for round in 0..ROUNDS {
        let mut set = FuturesUnordered::new();
        let mut senders = Vec::new();
        for i in 0..16usize {
            let (tx, rx) = oneshot::channel();
            senders.push((i, tx));
            set.push(async move { rx.await.unwrap() });
        }
        let threads: Vec<_> = (0..4)
            .map(|_| senders.split_off(senders.len() - 4))
            .map(|mine| {
                std::thread::spawn(move || {
                    for (i, tx) in mine {
                        if (i + round) % 3 == 0 {
                            std::thread::yield_now();
                        }
                        tx.send(i).unwrap();
                    }
                })
            })
            .collect();
        let mut got: Vec<usize> = block_on(set.collect());
        got.sort_unstable();
        assert_eq!(got, (0..16).collect::<Vec<_>>());
        threads.into_iter().for_each(|t| t.join().unwrap());
    }
}

// spec: none
// The same on a multi-thread runtime, where the set itself moves between
// threads, with the long-lived set and reused slots of a real caller.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_long_lived_set_on_a_multi_thread_runtime() {
    let run = async {
        let mut set = FuturesUnordered::new();
        let (mut started, mut sum) = (0u64, 0);
        loop {
            while set.len() < 32 && started < 5_000 {
                let i = started;
                started += 1;
                set.push(async move {
                    match i % 4 {
                        0 => i,
                        1 => tokio::spawn(async move { i }).await.unwrap(),
                        2 => {
                            tokio::task::yield_now().await;
                            i
                        }
                        _ => {
                            let t = tokio::spawn(tokio::task::yield_now());
                            t.await.unwrap();
                            i
                        }
                    }
                });
            }
            match set.next().await {
                Some(i) => sum += i,
                None => return sum,
            }
        }
    };
    let sum = tokio::time::timeout(Duration::from_secs(60), tokio::spawn(run));
    assert_eq!(
        sum.await.expect("a wake-up was lost").unwrap(),
        4_999 * 2_500
    );
}

// spec: none
// fsfast spawns tasks that own these types (e.g. fsfast-sftp src/handle.rs).
#[test]
fn sets_can_move_between_threads() {
    fn send<T: Send>(_: &T) {}
    fn sync<T: Sync>(_: &T) {}
    fn unpin<T: Unpin>(_: &T) {}
    let pinned = || async { std::marker::PhantomPinned };
    let mut set = FuturesUnordered::new();
    let mut queue = FuturesOrdered::new();
    set.push(pinned());
    queue.push_back(pinned());
    send(&set);
    sync(&set);
    unpin(&set);
    send(&queue);
    unpin(&queue);
}
