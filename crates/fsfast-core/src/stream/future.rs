//! The methods of futures, [`join_all`] and [`block_on`].

use std::any::Any;
use std::panic::{AssertUnwindSafe, UnwindSafe, catch_unwind};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Wake, Waker, ready};
use std::thread::{self, Thread};

use pin_project_lite::pin_project;

use super::slab::Slab;
use super::{Collect, FuturesOrdered, Shared, StreamExt};

/// A boxed future that can be sent to another thread.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Methods of every future.
pub trait FutureExt: Future {
    /// The future in a box, its type erased.
    fn boxed<'a>(self) -> BoxFuture<'a, Self::Output>
    where
        Self: Sized + Send + 'a,
    {
        Box::pin(self)
    }

    /// Make the future cloneable. It runs once, driven by whichever clones
    /// are polled, and every clone gives a clone of its output.
    fn shared(self) -> Shared<Self>
    where
        Self: Sized + Unpin,
        Self::Output: Clone,
    {
        Shared::new(self)
    }

    /// Poll the future once and drop it: its output if it was ready. By
    /// reference (`(&mut fut).now_or_never()`) the future stays, but
    /// nobody is woken for it until it is polled again.
    fn now_or_never(self) -> Option<Self::Output>
    where
        Self: Sized,
    {
        let mut cx = Context::from_waker(Waker::noop());
        match std::pin::pin!(self).poll(&mut cx) {
            Poll::Ready(output) => Some(output),
            Poll::Pending => None,
        }
    }

    /// Turn a panic of the future into an `Err` with its payload.
    fn catch_unwind(self) -> CatchUnwind<Self>
    where
        Self: Sized + UnwindSafe,
    {
        CatchUnwind { future: self }
    }
}

impl<F: Future + ?Sized> FutureExt for F {}

pin_project! {
    /// The future of [`FutureExt::catch_unwind`].
    #[derive(Debug)]
    #[must_use = "futures do nothing unless awaited"]
    pub struct CatchUnwind<F> {
        #[pin]
        future: F,
    }
}

impl<F: Future + UnwindSafe> Future for CatchUnwind<F> {
    type Output = Result<F::Output, Box<dyn Any + Send>>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let future = self.project().future;
        // Unwind safe: the caller said so of the future, and the context is
        // not used after a panic.
        match catch_unwind(AssertUnwindSafe(|| future.poll(cx))) {
            Ok(poll) => poll.map(Ok),
            Err(panic) => Poll::Ready(Err(panic)),
        }
    }
}

/// Up to this many futures, [`join_all`] polls all of them on every
/// wake-up. That needs no waker of their own, and costs at most this many
/// polls.
const POLL_ALL: usize = 30;

/// The future of [`join_all`].
#[must_use = "futures do nothing unless awaited"]
pub struct JoinAll<F: Future> {
    kind: Kind<F>,
}

enum Kind<F: Future> {
    /// Each index has a future or, when it is done, an output.
    Few {
        futures: Slab<F>,
        outputs: Vec<Option<F::Output>>,
    },
    Many(Collect<FuturesOrdered<F>, Vec<F::Output>>),
}

/// Outputs are never pinned, and the futures are pinned on the heap.
impl<F: Future> Unpin for JoinAll<F> {}

/// Run all futures concurrently on this task and give their outputs in the
/// order of the futures.
///
/// All futures start with the first poll, in order. If the iterator says
/// that it has at most 30, all that are not done are polled on every wake-up
/// of the task, in order. Otherwise they run as in a [`FuturesOrdered`],
/// where only woken futures are polled.
pub fn join_all<I>(futures: I) -> JoinAll<I::Item>
where
    I: IntoIterator,
    I::Item: Future,
{
    let iter = futures.into_iter();
    let kind = if iter.size_hint().1.is_some_and(|n| n <= POLL_ALL) {
        let (mut futures, mut outputs) = (Slab::new(), Vec::with_capacity(iter.size_hint().0));
        for (i, future) in iter.enumerate() {
            futures.insert(i, future);
            outputs.push(None);
        }
        Kind::Few { futures, outputs }
    } else {
        Kind::Many(iter.collect::<FuturesOrdered<_>>().collect())
    };
    JoinAll { kind }
}

impl<F: Future> Future for JoinAll<F> {
    type Output = Vec<F::Output>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        match &mut self.kind {
            Kind::Few { futures, outputs } => {
                let mut running = false;
                for (i, output) in outputs.iter_mut().enumerate() {
                    if let Some(future) = futures.get(i) {
                        if let Poll::Ready(value) = future.poll(cx) {
                            *output = Some(value);
                            futures.remove(i);
                        } else {
                            running = true;
                        }
                    }
                }
                if running {
                    return Poll::Pending;
                }
                // Every one is there; `flatten` alone does not know that and
                // would grow the vector step by step.
                let mut all = Vec::with_capacity(outputs.len());
                all.extend(std::mem::take(outputs).into_iter().flatten());
                Poll::Ready(all)
            }
            Kind::Many(all) => Poll::Ready(ready!(Pin::new(all).poll(cx))),
        }
    }
}

/// Wakes a thread that is parked in [`block_on`].
struct Unpark {
    thread: Thread,
    /// Set by a wake-up. The token of `park` alone is not enough: the
    /// future may park and unpark the thread for reasons of its own.
    woken: AtomicBool,
}

impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.woken.store(true, Ordering::Release);
        self.thread.unpark();
    }
}

/// Run `future` on this thread, which sleeps while the future waits.
///
/// Only for threads without a runtime: it starts none, so the future must
/// not need tokio's timers or sockets, and inside a runtime it would block
/// a worker.
pub fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = std::pin::pin!(future);
    let unpark = Arc::new(Unpark {
        thread: thread::current(),
        woken: AtomicBool::new(false),
    });
    let waker = Waker::from(unpark.clone());
    let mut cx = Context::from_waker(&waker);
    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut cx) {
            return output;
        }
        while !unpark.woken.swap(false, Ordering::Acquire) {
            thread::park();
        }
    }
}
