//! The small combinators, and the std and tokio pieces that replace others.

use std::panic::AssertUnwindSafe;
use std::time::Duration;

use fsfast_core::stream::{
    self, BoxFuture, BoxStream, FutureExt, StreamExt, TryStreamExt, block_on, join_all,
};
use tokio::sync::oneshot;
use tokio::time::sleep;

// spec: none
// futures-util 0.3.34, src/stream/unfold.rs, as fsfast-ftp's `ls_pages` uses
// it.
#[tokio::test]
async fn unfold_gives_items_until_none() {
    let mut pages: BoxStream<'_, u32> = stream::unfold(0u32, |i| async move {
        tokio::task::yield_now().await;
        (i < 3).then_some((i * 10, i + 1))
    })
    .boxed();
    let mut got = Vec::new();
    while let Some(p) = pages.next().await {
        got.push(p);
    }
    assert_eq!(got, [0, 10, 20]);
    assert_eq!(pages.next().await, None);
}

// spec: none
// futures-util 0.3.34, src/stream/try_stream/{try_collect,try_filter_map}.rs,
// as fsfast-http's `find` uses them.
#[tokio::test]
async fn try_collect_stops_at_the_first_error() {
    let seen = std::cell::RefCell::new(Vec::new());
    let run = |fail: i32| {
        let seen = &seen;
        seen.borrow_mut().clear();
        stream::iter((0..6).map(move |i| async move {
            tokio::task::yield_now().await;
            seen.borrow_mut().push(i);
            if i == fail {
                Err(i)
            } else {
                Ok((i % 2 == 0).then_some(i))
            }
        }))
        .buffered(2)
        .try_filter_map(|x| async move { Ok(x) })
        .try_collect::<Vec<_>>()
    };
    assert_eq!(run(99).await, Ok(vec![0, 2, 4]));
    assert_eq!(run(2).await, Err(2));
    assert!(seen.borrow().len() <= 4, "{seen:?}");
}

// spec: none
// futures-util 0.3.34, src/future/future/{mod,catch_unwind}.rs.
#[test]
fn now_or_never_and_catch_unwind() {
    assert_eq!(async { 1 }.now_or_never(), Some(1));
    assert_eq!(std::future::pending::<()>().now_or_never(), None);
    // By reference the future lives on (fsfast-smb, src/ops.rs).
    let (tx, mut rx) = oneshot::channel();
    assert!((&mut rx).now_or_never().is_none());
    tx.send(5).unwrap();
    assert_eq!((&mut rx).now_or_never(), Some(Ok(5)));

    let fails = async {
        tokio::task::yield_now().await;
        std::panic::resume_unwind(Box::new("payload"));
    };
    let caught: Result<(), _> = block_on(AssertUnwindSafe(fails).catch_unwind());
    assert_eq!(caught.unwrap_err().downcast_ref(), Some(&"payload"));
    assert_eq!(
        block_on(AssertUnwindSafe(async { 3 }).catch_unwind()).unwrap(),
        3
    );
}

// spec: none
// std, core/src/task/wake.rs, `Waker::wake`: a wake-up is followed by a poll,
// also when the future used the thread's park token itself (alloc/src/task.rs
// warns of "intermediate calls to `thread::unpark`").
#[test]
fn block_on_survives_foreign_unparks_and_nesting() {
    let (tx, rx) = oneshot::channel();
    let me = std::thread::current();
    let t = std::thread::spawn(move || {
        for _ in 0..20 {
            me.unpark();
            std::thread::yield_now();
        }
        std::thread::sleep(Duration::from_millis(5));
        tx.send(7).unwrap();
    });
    let mut polls = 0;
    let mut rx = Box::pin(rx);
    let got = block_on(std::future::poll_fn(|cx| {
        polls += 1;
        // Eats a token that may be ours.
        cx.waker().wake_by_ref();
        if polls < 3 {
            block_on(async {});
            std::thread::park_timeout(Duration::from_millis(1));
            return std::task::Poll::Pending;
        }
        rx.as_mut().poll(cx)
    }));
    assert_eq!(got, Ok(7));
    t.join().unwrap();
}

// spec: none
// The replacement of `futures::join!` and `try_join` (futures-util 0.3.34
// polls in the order of the arguments): tokio 1.54, src/macros/join.rs,
// rotates unless told `biased;`.
#[tokio::test]
async fn biased_join_polls_in_the_order_of_the_arguments() {
    let polled = std::cell::RefCell::new(Vec::new());
    let f = |name: char| {
        let polled = &polled;
        async move {
            for _ in 0..3 {
                polled.borrow_mut().push(name);
                tokio::task::yield_now().await;
            }
        }
    };
    futures::join!(f('a'), f('b'));
    let theirs = polled.take();
    tokio::join!(biased; f('a'), f('b'));
    assert_eq!(polled.take(), theirs);
    let ok = |name| {
        let f = f(name);
        async {
            f.await;
            Ok::<_, ()>(())
        }
    };
    tokio::try_join!(biased; ok('a'), ok('b')).unwrap();
    assert_eq!(polled.take(), theirs);
}

// spec: none
// The replacement of `abortable` in fsfast-py's src/ops.rs: a guard whose
// drop stops the other side (futures-util 0.3.34, src/abortable.rs: aborted
// before the first poll, the future is never polled).
#[tokio::test(start_paused = true)]
async fn a_dropped_sender_aborts_a_select() {
    let abortable = |work: BoxFuture<'static, u32>| {
        let (stop, stopped) = oneshot::channel::<()>();
        let run = async move {
            tokio::select! {
                biased;
                _ = stopped => None,
                out = work => Some(out),
            }
        };
        (run, stop)
    };
    let (run, _stop) = abortable(async { 1 }.boxed());
    assert_eq!(run.await, Some(1));

    let (run, stop) = abortable(async { panic!("polled") }.boxed());
    drop(stop);
    assert_eq!(run.await, None);

    let (run, stop) = abortable(std::future::pending().boxed());
    let stopper = async move {
        sleep(Duration::from_secs(1)).await;
        drop(stop);
    };
    assert_eq!(tokio::join!(run, stopper).0, None);
}

// spec: none
// Documented on `join_all`: concurrent, outputs in the order of the futures.
#[tokio::test(start_paused = true)]
async fn join_all_runs_concurrently() {
    for n in [0u64, 1, 30, 31, 100] {
        let start = tokio::time::Instant::now();
        let wait = |i| async move {
            sleep(Duration::from_millis(200 - i)).await;
            i
        };
        assert_eq!(join_all((0..n).map(wait)).await, (0..n).collect::<Vec<_>>());
        assert!(start.elapsed() <= Duration::from_millis(201));
    }
}
