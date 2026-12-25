//! The concurrency limit of `buffered` and `buffer_unordered`.

use std::cell::Cell;
use std::task::{Context, Poll};
use std::time::Duration;

use fsfast_core::stream::{self, Stream, StreamExt};
use tokio::time::sleep;

/// How many futures are running, and the most there ever were.
#[derive(Default)]
struct Gauge {
    now: Cell<usize>,
    most: Cell<usize>,
}

impl Gauge {
    async fn run(&self, i: u64) -> u64 {
        self.now.set(self.now.get() + 1);
        self.most.set(self.most.get().max(self.now.get()));
        // Later ones finish first, in groups.
        sleep(Duration::from_millis(50 - i % 7)).await;
        self.now.set(self.now.get() - 1);
        i
    }
}

// spec: none
// Documented on `StreamExt::buffered` and `buffer_unordered`. The limit has
// to be reached as well: a test that only looks for more proves nothing.
#[tokio::test(start_paused = true)]
async fn the_limit_is_reached_and_never_exceeded() {
    for limit in [1, 2, 7, 16, 64] {
        let gauge = Gauge::default();
        let items = stream::iter((0..100).map(|i| gauge.run(i)));
        let got: Vec<u64> = items.buffered(limit).collect().await;
        assert_eq!(got, (0..100).collect::<Vec<_>>());
        assert_eq!(gauge.most.get(), limit);

        let gauge = Gauge::default();
        let items = stream::iter((0..100).map(|i| gauge.run(i)));
        let mut got: Vec<u64> = items.buffer_unordered(limit).collect().await;
        if limit > 7 {
            assert_ne!(got, (0..100).collect::<Vec<_>>(), "as they complete");
        }
        got.sort_unstable();
        assert_eq!(got, (0..100).collect::<Vec<_>>());
        assert_eq!(gauge.most.get(), limit);
    }
}

// spec: none
// Fewer items than the limit all run at once.
#[tokio::test(start_paused = true)]
async fn a_limit_above_the_number_of_items_runs_them_all() {
    let gauge = Gauge::default();
    let items = stream::iter((0..5).map(|i| gauge.run(i)));
    assert_eq!(items.buffered(1_000_000).collect::<Vec<_>>().await.len(), 5);
    assert_eq!(gauge.most.get(), 5);
}

// spec: none
// futures-core 0.3.34, `Stream::poll_next`: on `Pending`, "implementations
// will ensure that the current task will be notified". With a limit of 0 the
// futures crate returns `Pending` and nobody ever wakes the task; here 0
// counts as 1.
#[tokio::test(start_paused = true)]
async fn a_limit_of_zero_does_not_hang() {
    let gauge = Gauge::default();
    let items = stream::iter((0..3).map(|i| gauge.run(i)));
    let got: Vec<u64> = items.buffered(0).collect().await;
    assert_eq!((got.len(), gauge.most.get()), (3, 1));
    let items = stream::iter((0..3).map(|i| gauge.run(i)));
    let got: Vec<u64> = items.buffer_unordered(0).collect().await;
    assert_eq!((got.len(), gauge.most.get()), (3, 1));

    let mut theirs = std::pin::pin!(futures::StreamExt::buffered(
        futures::stream::iter([std::future::ready(1)]),
        0
    ));
    let (task, waker) = crate::harness::Task::new();
    let poll = futures::Stream::poll_next(theirs.as_mut(), &mut Context::from_waker(&waker));
    assert_eq!((poll, task.wakes()), (Poll::Pending, 0));
}

// spec: none
// Documented on `StreamExt::buffered`: a finished output that waits for an
// earlier one still counts, so memory is bounded by the limit.
#[tokio::test(start_paused = true)]
async fn a_slow_first_future_holds_back_the_start_of_later_ones() {
    let started = Cell::new(0);
    let items = stream::iter((0..20u64).map(|i| {
        let started = &started;
        async move {
            started.set(started.get() + 1);
            sleep(Duration::from_millis(if i == 0 { 100 } else { 1 })).await;
            i
        }
    }));
    let mut s = std::pin::pin!(items.buffered(4));
    let early = tokio::time::timeout(Duration::from_millis(50), s.next()).await;
    assert!(early.is_err());
    assert_eq!(started.get(), 4);
    assert_eq!(s.next().await, Some(0));
    assert_eq!(s.size_hint(), (19, Some(19)));
}
