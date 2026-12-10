// A tokio-semantics semaphore for the models, built on the checker's mutex
// (`super::Mutex`, every lock a scheduling point). Included by both
// `loom_rt` and `shuttle_rt` (see lib.rs); plain comments only, as for any
// `include!`d file.
//
// What `elastic.rs` relies on, as tokio does it:
// * FIFO queue; permits released go to the head waiter first, possibly in
//   part (tokio assigns released permits to the front waiter as they come),
//   and nobody behind an unsatisfied head overtakes it;
// * a dropped (cancelled) waiter's partial grant is released again, on to
//   the next waiters: the path that bypasses `ElasticSemaphore::give`;
// * `forget_permits`, `add_permits`, `try_acquire_many`, `MAX_PERMITS`.
//
// shuttle-tokio's semaphore cannot stand in (Phase 0 spike 2,
// docs/dst/spikes.md): no `forget_permits`, and all-or-nothing grants.
// Under loom only the synchronous operations are used (loom models are
// synchronous); `acquire_many` compiles there but is never polled.

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll, Waker};

use super::Mutex;

#[derive(Debug, Default)]
struct Waiter {
    id: u64,
    need: usize,
    assigned: usize,
    waker: Option<Waker>,
}

#[derive(Debug, Default)]
struct State {
    permits: usize,
    queue: VecDeque<Waiter>,
    next_id: u64,
}

impl State {
    /// Release `n` permits: FIFO to the waiters, the rest to the pool.
    fn release(&mut self, mut n: usize) {
        for w in self.queue.iter_mut() {
            if n == 0 {
                break;
            }
            let give = n.min(w.need - w.assigned);
            w.assigned += give;
            n -= give;
            if w.assigned == w.need {
                if let Some(k) = w.waker.take() {
                    k.wake();
                }
            } else {
                break;
            }
        }
        self.permits += n;
    }
}

/// See the file comment.
#[derive(Debug)]
pub struct Semaphore {
    state: Mutex<State>,
}

/// Never returned (the models never close the semaphore).
#[derive(Debug)]
pub struct AcquireError;

/// No permits available right now.
#[derive(Debug)]
pub struct TryAcquireError;

/// Permits held; `elastic.rs` always forgets them.
#[derive(Debug)]
pub struct Permit;

impl Permit {
    /// Keep the permits out of the semaphore (they are accounted by the caller).
    pub fn forget(self) {}
}

impl Semaphore {
    /// tokio's limit.
    pub const MAX_PERMITS: usize = usize::MAX >> 3;

    /// A semaphore with `permits` available.
    pub fn new(permits: usize) -> Self {
        Semaphore {
            state: Mutex::new(State {
                permits,
                ..State::default()
            }),
        }
    }

    /// Permits in the pool (not assigned to a waiter).
    pub fn available_permits(&self) -> usize {
        self.state.lock().permits
    }

    /// Release `n` permits (to the waiters first).
    pub fn add_permits(&self, n: usize) {
        self.state.lock().release(n);
    }

    /// Remove up to `n` permits from the pool; returns how many.
    pub fn forget_permits(&self, n: usize) -> usize {
        let mut s = self.state.lock();
        let got = s.permits.min(n);
        s.permits -= got;
        got
    }

    /// `n` permits if the pool has them now.
    pub fn try_acquire_many(&self, n: u32) -> Result<Permit, TryAcquireError> {
        let mut s = self.state.lock();
        let n = n as usize;
        if s.permits >= n {
            s.permits -= n;
            Ok(Permit)
        } else {
            Err(TryAcquireError)
        }
    }

    /// Wait for `n` permits.
    pub fn acquire_many(&self, n: u32) -> Acquire<'_> {
        Acquire {
            sem: self,
            need: n as usize,
            id: None,
            done: false,
        }
    }
}

/// The `acquire_many` future.
pub struct Acquire<'a> {
    sem: &'a Semaphore,
    need: usize,
    id: Option<u64>,
    done: bool,
}

impl Future for Acquire<'_> {
    type Output = Result<Permit, AcquireError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let sem = self.sem;
        let mut s = sem.state.lock();
        match self.id {
            None => {
                // Take what is there now and queue for the rest, as tokio
                // does. Permits stay in the pool only while no waiter is
                // unsatisfied, so this cannot overtake anyone.
                let take = s.permits.min(self.need);
                s.permits -= take;
                if take == self.need {
                    self.done = true;
                    return Poll::Ready(Ok(Permit));
                }
                let id = s.next_id;
                s.next_id += 1;
                s.queue.push_back(Waiter {
                    id,
                    need: self.need,
                    assigned: take,
                    waker: Some(cx.waker().clone()),
                });
                self.id = Some(id);
                Poll::Pending
            }
            Some(id) => {
                let i = s.queue.iter().position(|w| w.id == id).expect("queued");
                if s.queue[i].assigned == s.queue[i].need {
                    s.queue.remove(i);
                    drop(s);
                    self.done = true;
                    self.id = None;
                    return Poll::Ready(Ok(Permit));
                }
                s.queue[i].waker = Some(cx.waker().clone());
                Poll::Pending
            }
        }
    }
}

impl Drop for Acquire<'_> {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        if let Some(id) = self.id {
            // Cancelled while queued: the partial grant goes back (and on
            // to the next waiters), as in tokio.
            let mut s = self.sem.state.lock();
            if let Some(i) = s.queue.iter().position(|w| w.id == id) {
                let w = s.queue.remove(i).expect("present");
                s.release(w.assigned);
            }
        }
    }
}
