//! [`Shared`]: one future, awaited in several places.

use std::fmt;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::task::{Context, Poll, Wake, Waker};

/// A future that can be cloned: see
/// [`FutureExt::shared`](super::FutureExt::shared).
///
/// The clone that is polled when the future can make progress polls it for
/// all. Dropping clones never stops the others, and the last one to go drops
/// the future. The output is cloned for each, except that the last clone
/// takes it.
///
/// # Panics
///
/// `poll` and [`Shared::peek`] panic when the future panicked in the poll of
/// another clone (the one that polled it gets the panic itself). `poll`
/// panics when it is called again after it returned the output.
#[must_use = "futures do nothing unless awaited"]
pub struct Shared<F: Future> {
    /// `None` once this clone has returned the output.
    inner: Option<Arc<Inner<F>>>,
    /// This clone's place in [`Waiting::wakers`].
    place: Option<usize>,
}

struct Inner<F: Future> {
    /// Set once, before `polling` is cleared for the last time.
    output: OnceLock<F::Output>,
    /// Taken out by the clone that polls it, so that no lock is held then.
    /// Only that clone (see `polling`) touches it: the lock is never waited
    /// for.
    future: Mutex<Option<F>>,
    /// Apart from the future, because the future holds a waker made of it.
    waiters: Arc<Waiters>,
}

struct Waiters {
    waiting: Mutex<Waiting>,
}

#[derive(Default)]
struct Waiting {
    /// The waker of each clone that waits. As few as there are clones, and
    /// a place is used again.
    wakers: Vec<Option<Waker>>,
    free: Vec<usize>,
    /// A clone is polling the future right now.
    polling: bool,
    /// Another clone came while it was.
    contended: bool,
    /// The future panicked and is gone.
    panicked: bool,
}

/// What a clone that wants to poll finds.
enum Turn {
    Mine,
    Wait,
    Done,
    Panicked,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // Nothing panics half way through a change under these locks.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Waiters {
    /// Wake every clone that waits, but the one at `except`.
    fn wake_all(&self, change: impl FnOnce(&mut Waiting) -> bool, except: Option<usize>) {
        let mut woken = Vec::new();
        {
            let mut waiting = lock(&self.waiting);
            if change(&mut waiting) {
                let all = waiting.wakers.iter_mut().enumerate();
                let others = all.filter(|(i, _)| Some(*i) != except);
                woken.extend(others.filter_map(|(_, waker)| waker.take()));
            }
        }
        // Outside the lock: a waker may poll a clone right here.
        for waker in woken {
            waker.wake();
        }
    }
}

/// The waker the future gets: any clone can poll it next, and the ones that
/// wait may be dropped before they do, so all are woken.
impl Wake for Waiters {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.wake_all(|_| true, None);
    }
}

impl<F: Future> Shared<F> {
    pub(super) fn new(future: F) -> Self {
        Shared {
            inner: Some(Arc::new(Inner {
                output: OnceLock::new(),
                future: Mutex::new(Some(future)),
                waiters: Arc::new(Waiters {
                    waiting: Mutex::default(),
                }),
            })),
            place: None,
        }
    }

    /// The output, if a clone has completed the future and this one has not
    /// returned it yet.
    pub fn peek(&self) -> Option<&F::Output> {
        let inner = self.inner.as_ref()?;
        let output = inner.output.get();
        if output.is_none() && lock(&inner.waiters.waiting).panicked {
            panic!("the shared future panicked");
        }
        output
    }
}

impl<F: Future + Unpin> Shared<F>
where
    F::Output: Clone,
{
    fn finish(&mut self) -> Poll<F::Output> {
        self.leave();
        let output = self.inner.take().and_then(|inner| {
            Arc::try_unwrap(inner).map_or_else(
                |inner| inner.output.get().cloned(),
                |mut inner| inner.output.take(),
            )
        });
        match output {
            Some(output) => Poll::Ready(output),
            None => panic!("a shared future was polled after it had completed"),
        }
    }
}

impl<F: Future> Shared<F> {
    /// Give up this clone's place among those that wait.
    fn leave(&mut self) {
        if let (Some(inner), Some(place)) = (&self.inner, self.place.take()) {
            let mut waiting = lock(&inner.waiters.waiting);
            let waker = waiting.wakers.get_mut(place).and_then(Option::take);
            waiting.free.push(place);
            drop(waiting);
            // Outside the lock: this may free a task.
            drop(waker);
        }
    }
}

impl<F: Future + Unpin> Future for Shared<F>
where
    F::Output: Clone,
{
    type Output = F::Output;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        let this = &mut *self;
        let inner = match &this.inner {
            Some(inner) if inner.output.get().is_none() => inner,
            _ => return this.finish(),
        };
        // Dropped after the lock.
        let _old;
        let turn = {
            let mut waiting = lock(&inner.waiters.waiting);
            if waiting.panicked {
                Turn::Panicked
            } else if inner.output.get().is_some() {
                Turn::Done
            } else {
                let place = *this.place.get_or_insert_with(|| {
                    waiting.free.pop().unwrap_or_else(|| {
                        waiting.wakers.push(None);
                        waiting.wakers.len() - 1
                    })
                });
                if let Some(waker) = waiting.wakers.get_mut(place)
                    && !waker.as_ref().is_some_and(|w| w.will_wake(cx.waker()))
                {
                    _old = waker.replace(cx.waker().clone());
                }
                if waiting.polling {
                    waiting.contended = true;
                    Turn::Wait
                } else {
                    waiting.polling = true;
                    Turn::Mine
                }
            }
        };
        match turn {
            Turn::Mine => {}
            Turn::Wait => return Poll::Pending,
            Turn::Done => return this.finish(),
            Turn::Panicked => panic!("the shared future panicked"),
        }

        let mut turn = PollTurn {
            waiters: &inner.waiters,
            place: this.place,
            ended: false,
        };
        let Some(mut future) = lock(&inner.future).take() else {
            // It is only ever gone with an output or a panic, seen above.
            debug_assert!(false, "the shared future is missing");
            return Poll::Pending;
        };
        let waker = Waker::from(inner.waiters.clone());
        match Pin::new(&mut future).poll(&mut Context::from_waker(&waker)) {
            Poll::Pending => {
                *lock(&inner.future) = Some(future);
                turn.end(false);
                Poll::Pending
            }
            Poll::Ready(output) => {
                // Cannot be set already: there is one future.
                let _ = inner.output.set(output);
                drop(future);
                turn.end(true);
                drop(turn);
                this.finish()
            }
        }
    }
}

/// The right to poll the future. Dropped without [`PollTurn::end`] when the
/// future panics.
struct PollTurn<'a> {
    waiters: &'a Waiters,
    place: Option<usize>,
    ended: bool,
}

impl PollTurn<'_> {
    /// Let the others know if there is something for them: the output (`done`;
    /// the future need not have woken anybody for it), or that they may have
    /// missed a wake-up of the future. A clone that came while this one was
    /// polling relies on this one to poll again; but this one may be dropped
    /// instead.
    fn end(&mut self, done: bool) {
        self.ended = true;
        self.waiters.wake_all(
            |waiting| {
                waiting.polling = false;
                std::mem::take(&mut waiting.contended) || done
            },
            self.place,
        );
    }
}

impl Drop for PollTurn<'_> {
    fn drop(&mut self) {
        if !self.ended {
            let panicked = |waiting: &mut Waiting| {
                waiting.polling = false;
                waiting.panicked = true;
                true
            };
            self.waiters.wake_all(panicked, self.place);
        }
    }
}

impl<F: Future> Clone for Shared<F> {
    fn clone(&self) -> Self {
        Shared {
            inner: self.inner.clone(),
            place: None,
        }
    }
}

impl<F: Future> Drop for Shared<F> {
    fn drop(&mut self) {
        self.leave();
    }
}

impl<F: Future> fmt::Debug for Shared<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let done = self.inner.as_ref().map(|i| i.output.get().is_some());
        f.debug_struct("Shared")
            .field("done", &done)
            .finish_non_exhaustive()
    }
}
