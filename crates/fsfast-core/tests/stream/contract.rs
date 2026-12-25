//! The contracts of std and of the `Stream` trait, clause by clause.

use std::pin::{Pin, pin};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Wake, Waker};

use fsfast_core::stream::{
    self, FutureExt, FuturesOrdered, FuturesUnordered, Stream, StreamExt, TryStreamExt, join_all,
};

use crate::harness::{Script, Step, Task, World};

fn waits(n: usize) -> Script {
    Script {
        steps: vec![
            Step {
                keep: true,
                ..Step::default()
            };
            n
        ],
        ..Script::default()
    }
}

/// Polls something once with this waker: `true` while it is pending.
type Poller = Box<dyn FnMut(&Waker) -> bool>;

/// Everything that holds a waker, over one future that waits.
fn holders(world: &World) -> Vec<(&'static str, Poller)> {
    fn stream<S: Stream + 'static>(s: S) -> Poller {
        let mut s = Box::pin(s);
        Box::new(move |w| {
            s.as_mut()
                .poll_next(&mut Context::from_waker(w))
                .is_pending()
        })
    }
    fn future<F: Future + 'static>(f: F) -> Poller {
        let mut f = Box::pin(f);
        Box::new(move |w| f.as_mut().poll(&mut Context::from_waker(w)).is_pending())
    }
    let one = || world.future(waits(3));
    let mut set = FuturesUnordered::new();
    set.push(one());
    let mut queue = FuturesOrdered::new();
    queue.push_back(one());
    vec![
        ("FuturesUnordered", stream(set)),
        ("FuturesOrdered", stream(queue)),
        ("buffered", stream(stream::iter([one()]).buffered(4))),
        (
            "buffer_unordered",
            stream(stream::iter([one()]).buffer_unordered(4)),
        ),
        (
            "buffered, input",
            stream(world.input(vec![(3, waits(0))]).buffered(4)),
        ),
        ("once", stream(stream::once(one()))),
        ("join_all", future(join_all([one()]))),
        (
            "join_all, many",
            // The bound is above 30, so these run in a `FuturesOrdered`.
            future(join_all((0..40).filter(|i| *i == 0).map({
                let world = world.clone();
                move |_| world.future(waits(3))
            }))),
        ),
        ("shared", future(Box::pin(one()).shared())),
    ]
}

// spec: none
// std, core/src/future/future.rs, `Future::poll`: "on multiple calls to
// `poll`, only the `Waker` from the `Context` passed to the most recent call
// should be scheduled to receive a wakeup"; futures-core 0.3.34,
// `Stream::poll_next`, `Pending`: "the current task will be notified when the
// next value may be ready".
#[test]
fn the_waker_of_the_most_recent_poll_is_woken_and_no_other() {
    let world = World::default();
    for (name, mut poll) in holders(&world) {
        let (first, first_waker) = Task::new();
        let (second, second_waker) = Task::new();
        // Twice: a set that looked at all its futures gives way first.
        assert!(poll(&first_waker) && poll(&first_waker), "{name}");
        assert!(poll(&second_waker), "{name}");
        // What was woken in passing does not count.
        first.reset();
        second.reset();
        (0..20).for_each(|id| world.wake(id));
        world.wake_input();
        // The input of `Input` keeps every waker it saw, so only there the
        // first task may be woken as well.
        if name != "buffered, input" {
            // The scripted future keeps the wakers of all its polls; where it
            // is given the task's own waker it is the one that breaks the
            // rule, not the type under test.
            let passes_through = matches!(name, "once" | "join_all");
            assert!(passes_through || first.wakes() == 0, "{name}");
        }
        assert!(second.wakes() > 0, "{name}");
    }
}

// spec: none
// The same source, from the other side: `Waker::will_wake` (core/src/task/
// wake.rs) "is primarily used for optimization". A child sees the same waker
// at every poll, so it need not clone it again.
#[test]
fn a_future_sees_the_same_waker_at_every_poll() {
    let mut set = FuturesUnordered::new();
    let mut last: Option<Waker> = None;
    let mut polls = 0;
    set.push(std::future::poll_fn(move |cx| {
        if let Some(last) = &last {
            assert!(last.will_wake(cx.waker()));
        }
        last = Some(cx.waker().clone());
        cx.waker().wake_by_ref();
        polls += 1;
        if polls == 5 {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    }));
    // Polled by another task each time.
    for i in 1.. {
        let (_, waker) = Task::new();
        let poll = Pin::new(&mut set).poll_next(&mut Context::from_waker(&waker));
        if poll.is_ready() {
            assert_eq!(i, 5);
            break;
        }
    }
}

// spec: none
// futures-core 0.3.34, `Stream::poll_next`, "Panics": after the end a stream
// "may panic, block forever, or cause other kinds of problems". Ours all
// return `Ready(None)` again (documented on `Stream`), also when their input
// is one that must not be polled again (`Input` asserts it).
#[test]
fn every_stream_stays_at_its_end() {
    fn check<S: Stream>(name: &str, s: S) {
        let mut s = pin!(s);
        let mut cx = Context::from_waker(Waker::noop());
        for _ in 0..100 {
            if let Poll::Ready(None) = s.as_mut().poll_next(&mut cx) {
                for _ in 0..3 {
                    assert!(
                        matches!(s.as_mut().poll_next(&mut cx), Poll::Ready(None)),
                        "{name}"
                    );
                    let (low, high) = s.size_hint();
                    assert_eq!(low, 0, "{name}");
                    assert!(high.is_none() || high == Some(0), "{name}");
                }
                return;
            }
        }
        panic!("{name} did not end");
    }
    let world = World::default();
    let input = || world.input(vec![(0, waits(0)), (0, waits(0))]);
    let ready = std::future::ready::<Result<i32, ()>>;
    check("iter", stream::iter([1, 2]));
    check("once", stream::once(ready(Ok(1))));
    check(
        "unfold",
        stream::unfold(0, |i| async move { (i < 3).then_some((i, i + 1)) }),
    );
    check("map", stream::iter([1, 2]).map(|i| i + 1));
    check("buffered", input().buffered(1));
    check("buffer_unordered", input().buffer_unordered(1));
    check(
        "empty set",
        FuturesUnordered::<std::future::Ready<()>>::new(),
    );
    check(
        "empty queue",
        FuturesOrdered::<std::future::Ready<()>>::new(),
    );
    check(
        "try_filter_map",
        stream::iter([Ok(1), Err(()), Ok(3)]).try_filter_map(move |i| ready(Ok(i)).map_some()),
    );
}

/// `Ok(v)` to `Ok(Some(v))`, to keep the table above short.
trait MapSome<T, E>: Future<Output = Result<T, E>> + Sized {
    async fn map_some(self) -> Result<Option<T>, E> {
        self.await.map(Some)
    }
}
impl<F: Future<Output = Result<T, E>>, T, E> MapSome<T, E> for F {}

// spec: none
// futures-core 0.3.34, `Stream::size_hint`: "the implementation should
// provide a correct estimation".
#[tokio::test]
async fn size_hints_bound_what_follows() {
    async fn check<S: Stream>(name: &str, s: S) {
        let mut s = pin!(s);
        let (mut hints, mut items) = (vec![s.size_hint()], 0);
        while s.next().await.is_some() {
            items += 1;
            hints.push(s.size_hint());
        }
        for (taken, (low, high)) in hints.into_iter().enumerate() {
            let left = items - taken;
            assert!(low <= left && high.is_none_or(|h| left <= h), "{name}");
        }
    }
    let yielding = |i: i32| async move {
        for _ in 0..i % 3 {
            tokio::task::yield_now().await;
        }
        Ok::<_, ()>((i % 2 == 0).then_some(i))
    };
    check("iter", stream::iter(0..7)).await;
    check("map", stream::iter(0..7).map(yielding)).await;
    check("once", stream::once(yielding(4))).await;
    check(
        "unfold",
        stream::unfold(0, |i| async move { (i < 5).then_some((i, i + 1)) }),
    )
    .await;
    check("buffered", stream::iter(0..9).map(yielding).buffered(4)).await;
    check(
        "unordered",
        stream::iter(0..9).map(yielding).buffer_unordered(4),
    )
    .await;
    check(
        "try_filter_map",
        stream::iter((0..9).map(Ok)).try_filter_map(yielding),
    )
    .await;
    // Bounds that do not fit are left out, not wrapped.
    struct Huge;
    impl Stream for Huge {
        type Item = std::future::Ready<()>;
        fn poll_next(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            Poll::Ready(Some(std::future::ready(())))
        }
        fn size_hint(&self) -> (usize, Option<usize>) {
            (usize::MAX, Some(usize::MAX))
        }
    }
    let mut s = Huge.buffered(3);
    assert_eq!(s.next().await, Some(()));
    assert_eq!(s.size_hint(), (usize::MAX, None));
}

/// Wakes nothing, but polls another stream right in `wake`, as an executor
/// may ("a waker may be invoked from any thread"; std does not say that
/// `wake` returns before the task runs).
struct Reenter {
    set: std::sync::Mutex<Option<FuturesUnordered<crate::harness::Scripted>>>,
    entered: AtomicBool,
}

impl Wake for Reenter {
    fn wake(self: Arc<Self>) {
        if let Some(set) = self.set.lock().unwrap().as_mut() {
            self.entered.store(true, Ordering::SeqCst);
            let _ = Pin::new(set).poll_next(&mut Context::from_waker(Waker::noop()));
        }
    }
}

// spec: none
// std, core/src/task/wake.rs, `Waker::wake`: nothing forbids an executor to
// run the task inside `wake`. No lock of the set may be held then.
#[test]
fn an_executor_may_poll_inside_wake() {
    let world = World::default();
    let mut set = FuturesUnordered::new();
    set.push(world.future(waits(5)));
    let executor = Arc::new(Reenter {
        set: std::sync::Mutex::new(None),
        entered: AtomicBool::new(false),
    });
    let waker = Waker::from(executor.clone());
    for _ in 0..2 {
        let poll = Pin::new(&mut set).poll_next(&mut Context::from_waker(&waker));
        assert!(poll.is_pending());
    }
    *executor.set.lock().unwrap() = Some(set);
    let before = world.polls();
    world.wake(0);
    assert!(executor.entered.load(Ordering::SeqCst));
    assert_eq!(world.polls(), before + 1);
    *executor.set.lock().unwrap() = None;
}
