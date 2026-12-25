//! The ready queue of [`FuturesUnordered`](super::FuturesUnordered): which
//! futures were woken, in which order, and whom to wake for it.
//!
//! This file holds everything that runs on more than one thread, and nothing
//! else does: `fsfast-models` compiles the same source against loom's
//! primitives (crates/fsfast-models/build.rs, `stream_ready`).

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::task::{Wake, Waker};

/// Key of the entry of a future that was never polled: it has no [`Node`]
/// yet, and nobody but the set itself can have queued it.
pub(crate) const FRESH: u64 = 0;

/// The room a set makes at first. Growing from nothing would take three
/// allocations to get here, and most sets of fsfast run about this many.
pub(crate) const FIRST: usize = 16;

/// "Poll the future in `slot`."
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Entry {
    pub(crate) slot: usize,
    /// The key of the node that was woken. A slot is used again after its
    /// future is done, so a slot alone could name the wrong future.
    pub(crate) key: u64,
}

/// Append to a queue, which starts with room for [`FIRST`] entries.
pub(crate) fn push(queue: &mut VecDeque<Entry>, entry: Entry) {
    if queue.capacity() == 0 {
        queue.reserve(FIRST);
    }
    queue.push_back(entry);
}

struct State {
    woken: VecDeque<Entry>,
    /// The task to wake, set while the set has nothing to poll. Taken by the
    /// first wake-up: later ones need not wake a task that is woken already.
    parent: Option<Waker>,
}

/// The part of the set that its wakers share.
pub(crate) struct ReadyQueue {
    state: Mutex<State>,
    /// Whether `woken` has entries, so that a push need not lock.
    any: AtomicBool,
}

impl ReadyQueue {
    pub(crate) fn new() -> Self {
        ReadyQueue {
            state: Mutex::new(State {
                woken: VecDeque::new(),
                parent: None,
            }),
            any: AtomicBool::new(false),
        }
    }

    /// Nothing under this lock can leave the state half changed, so a
    /// panic elsewhere (a foreign waker's `clone`) does not spoil it.
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn enqueue(&self, entry: Entry) {
        let parent = {
            let mut state = self.lock();
            push(&mut state.woken, entry);
            self.any.store(true, Ordering::Release);
            state.parent.take()
        };
        // Outside the lock: an executor may poll the task right here.
        if let Some(parent) = parent {
            parent.wake();
        }
    }

    /// Append the entries woken so far to `to`, oldest first.
    pub(crate) fn drain_into(&self, to: &mut VecDeque<Entry>) {
        if self.any.load(Ordering::Acquire) {
            self.take_woken(&mut self.lock(), to);
        }
    }

    fn take_woken(&self, state: &mut State, to: &mut VecDeque<Entry>) {
        if to.is_empty() {
            // Both buffers keep their capacity: no allocation per round.
            std::mem::swap(&mut state.woken, to);
        } else {
            to.append(&mut state.woken);
        }
        self.any.store(false, Ordering::Relaxed);
    }

    /// Wait: have `waker` woken by the next wake-up and return `true`, or
    /// return `false` with the entries in `to` when there already was one.
    ///
    /// Looking and registering are one critical section, so a wake-up is
    /// either seen here or finds the waker.
    pub(crate) fn park(&self, waker: &Waker, to: &mut VecDeque<Entry>) -> bool {
        // Dropped after the lock: dropping a waker may free a task.
        let _old;
        let mut state = self.lock();
        if !state.woken.is_empty() {
            self.take_woken(&mut state, to);
            return false;
        }
        // Only the waker of the most recent poll is to be woken
        // (std::future::Future::poll), so another one is replaced.
        if !state.parent.as_ref().is_some_and(|w| w.will_wake(waker)) {
            _old = state.parent.replace(waker.clone());
        }
        true
    }

    /// Let go of the parent task. Wakers of the set may outlive it.
    pub(crate) fn close(&self) {
        let parent = self.lock().parent.take();
        drop(parent);
    }
}

/// One future's waker.
pub(crate) struct Node {
    queue: Arc<ReadyQueue>,
    pub(crate) slot: usize,
    /// Unique in the set, never [`FRESH`].
    pub(crate) key: u64,
    /// Whether the node has an entry in the queue, or its future is done.
    /// Either way there is nothing to do for a wake-up.
    queued: AtomicBool,
}

impl Node {
    pub(crate) fn new(queue: Arc<ReadyQueue>, slot: usize, key: u64) -> Self {
        Node {
            queue,
            slot,
            key,
            queued: AtomicBool::new(false),
        }
    }

    /// Call before the future is polled: a wake-up from now on queues it
    /// again. A swap and not a store, because a wake-up that found the flag
    /// set must happen before this poll (std::task::Waker::wake).
    pub(crate) fn begin_poll(&self) {
        self.queued.swap(false, Ordering::AcqRel);
    }

    /// Whether the future was woken since [`Node::begin_poll`].
    pub(crate) fn is_queued(&self) -> bool {
        self.queued.load(Ordering::Relaxed)
    }

    /// The future is done: ignore wake-ups from now on. Returns whether an
    /// entry of this node is still in a queue.
    pub(crate) fn retire(&self) -> bool {
        self.queued.swap(true, Ordering::AcqRel)
    }

    /// Make a retired node without entries usable for the future in `slot`.
    pub(crate) fn reset(&mut self, slot: usize) {
        self.slot = slot;
        self.queued = AtomicBool::new(false);
    }
}

impl Wake for Node {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        if !self.queued.swap(true, Ordering::AcqRel) {
            self.queue.enqueue(Entry {
                slot: self.slot,
                key: self.key,
            });
        }
    }
}
