// A model of `tokio::sync::Notify`'s `notify_waiters` (the only wake-up the
// budget uses), on the checker's mutex. Included by `loom_rt` and
// `shuttle_rt` (see lib.rs).
//
// tokio's guarantee, reproduced: a `Notified` future receives every
// `notify_waiters()` call made after it was *created*, even before it is
// polled or enabled (tokio records the number of `notify_waiters` calls at
// creation). A call made before creation is not stored: that is what makes
// "register, then read the state" correct and "read, then register" a lost
// wake-up. `enable` is therefore a no-op here (in tokio it matters for
// `notify_one`, which the budget does not use).
//
// Each operation is atomic, as in tokio (whose waiter list sits behind an
// internal lock): the state is behind a `std::sync::Mutex`, not the
// checker's, so taking it is not a scheduling point, and no checker
// operation runs while it is held (so it can never block a checker
// thread). With the checker's mutex here, shuttle reported a deadlock of
// the uploader scenario in which a task waited for this lock with no task
// holding it (seed 6431121573406226812 at the time; recorded in
// docs/dst/concurrency.md): an artefact of the model, not of the engine.
//
// tokio's `notified()` and `notify_waiters()` each read or update an atomic
// first, which in production is a point where another thread can get in.
// `tick`, a checker atomic, puts a scheduling point there (its value is
// not used); without it a lost wake-up between reading some state and
// calling `notified()` could never be scheduled.

use std::future::Future;
use std::sync::atomic::Ordering;
use std::pin::Pin;
use std::task::{Context, Poll, Waker};

#[derive(Debug, Default)]
struct State {
    /// `notify_waiters` calls so far.
    calls: u64,
    wakers: Vec<Waker>,
}

/// See the file comment.
#[derive(Debug)]
pub struct Notify {
    state: std::sync::Mutex<State>,
    tick: super::atomic::AtomicU64,
}

impl Default for Notify {
    fn default() -> Self {
        Notify::new()
    }
}

impl Notify {
    /// A notifier nobody waits on.
    pub fn new() -> Self {
        Notify {
            state: std::sync::Mutex::new(State::default()),
            tick: super::atomic::AtomicU64::new(0),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A future completed by the next `notify_waiters` call.
    pub fn notified(&self) -> Notified<'_> {
        self.tick.load(Ordering::SeqCst);
        let calls = self.lock().calls;
        Notified { notify: self, calls }
    }

    /// Wake every `Notified` created before this call.
    pub fn notify_waiters(&self) {
        self.tick.fetch_add(1, Ordering::SeqCst);
        let wakers = {
            let mut s = self.lock();
            s.calls += 1;
            std::mem::take(&mut s.wakers)
        };
        for w in wakers {
            w.wake();
        }
    }
}

/// The `notified()` future.
#[derive(Debug)]
pub struct Notified<'a> {
    notify: &'a Notify,
    calls: u64,
}

impl Notified<'_> {
    /// No-op (see the file comment).
    pub fn enable(self: Pin<&mut Self>) {}
}

impl Future for Notified<'_> {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let mut s = self.notify.lock();
        if s.calls != self.calls {
            return Poll::Ready(());
        }
        s.wakers.push(cx.waker().clone());
        Poll::Pending
    }
}
