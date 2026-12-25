//! [`FuturesUnordered`]: many futures on one task, each polled only when it
//! was woken.

use std::collections::VecDeque;
use std::fmt;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, Waker};

use super::Stream;
use super::ready::{Entry, FIRST, FRESH, Node, ReadyQueue, push};
use super::slab::Slab;

/// What the set knows about a slot of its [`Slab`].
struct Slot {
    /// The waker of the future, from its first poll on. The node may stay
    /// (retired and without entries) when the future is done.
    node: Option<Arc<Node>>,
    /// `node` as a [`Waker`], kept so that a poll need not make one.
    waker: Option<Waker>,
    /// When the future was added or last returned `Pending`, on the set's
    /// own clock; 0 when the slot is empty.
    linked: u64,
    /// The next empty slot, when this one is empty.
    next_free: Option<usize>,
}

/// A set of futures, polled together and yielding their outputs in the order
/// in which they complete.
///
/// Each future has a waker of its own, and a poll of the set polls only the
/// futures that were woken: the work is proportional to the number of
/// wake-ups, not to the number of futures.
///
/// # Order
///
/// The set is deterministic: with the same pushes and wake-ups it does the
/// same thing. The simulator and seeded tests rely on that, and it is the
/// order of the `futures` crate's type of this name.
///
/// * Added futures and woken futures wait in one queue, first in, first
///   polled. A future that is woken twice before it is polled is polled once.
/// * A future is not polled when it is added, only by the next poll of the
///   set. A poll returns at the first future that completes, so futures
///   behind it in the queue start with a later poll.
/// * Dropping the set drops the futures it still has before it returns, the
///   one that was added or polled last first.
///
/// # Fairness
///
/// One poll of the set returns `Pending` early, having woken its task, when
/// two futures woke themselves while they were polled (`yield_now`, or
/// tokio's cooperative budget being used up) or when it has polled as many
/// times as it has futures. So a set of busy futures does not keep the
/// thread from other tasks.
///
/// # Panics
///
/// A panic of a future goes through to the caller. That future is dropped;
/// the others stay, and the set can be polled again.
#[must_use = "streams do nothing unless polled"]
pub struct FuturesUnordered<F> {
    futures: Slab<F>,
    slots: Vec<Slot>,
    /// The first empty slot.
    free: Option<usize>,
    len: usize,
    /// Futures to poll, in order. Entries in `shared` are younger than all
    /// of these. Taking them over in batches costs one lock per batch.
    queue: VecDeque<Entry>,
    shared: Arc<ReadyQueue>,
    /// A node nobody else has. Futures that complete at their first poll
    /// all use this one, so they cost no allocation for a waker.
    spare: Option<Arc<Node>>,
    last_key: u64,
    clock: u64,
}

impl<F> FuturesUnordered<F> {
    /// An empty set.
    pub fn new() -> Self {
        FuturesUnordered {
            futures: Slab::new(),
            slots: Vec::new(),
            free: None,
            len: 0,
            queue: VecDeque::new(),
            shared: Arc::new(ReadyQueue::new()),
            spare: None,
            last_key: FRESH,
            clock: 0,
        }
    }

    /// The number of futures that have not completed.
    pub fn len(&self) -> usize {
        self.len
    }

    /// Whether every future has completed.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Add a future. It is polled when the set is polled next, which the
    /// caller has to do: adding a future wakes nobody.
    pub fn push(&mut self, future: F) {
        // Futures woken before this push are polled before this one.
        self.shared.drain_into(&mut self.queue);
        let i = self.free.unwrap_or(self.slots.len());
        self.futures.insert(i, future);
        self.clock += 1;
        if let Some(slot) = self.slots.get_mut(i) {
            self.free = slot.next_free.take();
            slot.linked = self.clock;
        } else {
            if self.slots.is_empty() {
                self.slots.reserve(FIRST);
            }
            self.slots.push(Slot {
                node: None,
                waker: None,
                linked: self.clock,
                next_free: None,
            });
        }
        self.len += 1;
        let entry = Entry {
            slot: i,
            key: FRESH,
        };
        push(&mut self.queue, entry);
    }

    /// Prepare the poll `entry` asks for. `None` when it is out of date: its
    /// future woke itself and then completed, or another thread was in the
    /// middle of waking it when it did, and the slot may serve another future
    /// by now.
    fn begin(&mut self, entry: Entry) -> Option<()> {
        let slot = self.slots.get_mut(entry.slot)?;
        if entry.key != FRESH {
            let node = slot.node.as_ref().filter(|n| n.key == entry.key)?;
            node.begin_poll();
            return Some(());
        }
        let node = match slot.node.take() {
            Some(own) => own,
            None => {
                let mut spare = self.spare.take();
                if let Some(node) = spare.as_mut().and_then(Arc::get_mut) {
                    node.reset(entry.slot);
                }
                spare.unwrap_or_else(|| {
                    self.last_key += 1;
                    Arc::new(Node::new(self.shared.clone(), entry.slot, self.last_key))
                })
            }
        };
        slot.waker = Some(Waker::from(node.clone()));
        slot.node = Some(node);
        Some(())
    }

    /// Drop the future in slot `i`, which is done or was cancelled.
    fn release(&mut self, i: usize) {
        let Some(slot) = self.slots.get_mut(i) else {
            return;
        };
        slot.linked = 0;
        slot.next_free = self.free.replace(i);
        self.len -= 1;
        let node = slot.node.take();
        slot.waker = None;
        // Dropping the future may wake it. That is nothing to poll for.
        let entry_left = node.as_ref().is_some_and(|n| n.retire());
        // Last of what matters, as it may panic; and before the node is
        // looked at, because the future often holds clones of its waker.
        self.futures.remove(i);
        // The node serves the next future if nobody can wake it any more
        // and no entry carries its key. Otherwise wake-ups meant for the old
        // future would reach the new one.
        if let Some(mut node) = node
            && !entry_left
            && let Some(own) = Arc::get_mut(&mut node)
        {
            own.reset(i);
            if self.spare.is_none() {
                self.spare = Some(node);
            } else if let Some(slot) = self.slots.get_mut(i) {
                slot.node = Some(node);
            }
        }
    }
}

/// Releases a slot when it is dropped: after its future completed, and also
/// when its `poll` panicked.
struct Release<'a, F> {
    set: &'a mut FuturesUnordered<F>,
    slot: usize,
    armed: bool,
}

impl<F> Drop for Release<'_, F> {
    fn drop(&mut self) {
        if self.armed {
            self.set.release(self.slot);
        }
    }
}

impl<F: Future> Stream for FuturesUnordered<F> {
    type Item = F::Output;

    /// `Ready(None)` when the set is empty. That is not final: after a push
    /// the set yields again.
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<F::Output>> {
        let len = self.len;
        let (mut polled, mut yielded) = (0, 0);
        loop {
            let this = &mut *self;
            let Some(entry) = this.queue.pop_front() else {
                if this.len == 0 {
                    return Poll::Ready(None);
                }
                if this.shared.park(cx.waker(), &mut this.queue) {
                    return Poll::Pending;
                }
                continue;
            };
            if this.begin(entry).is_none() {
                continue;
            }
            let mut guard = Release {
                slot: entry.slot,
                armed: true,
                set: this,
            };
            let set = &mut *guard.set;
            let (Some(future), Some(slot)) =
                (set.futures.get(entry.slot), set.slots.get_mut(entry.slot))
            else {
                debug_assert!(false, "an entry for an empty slot");
                guard.armed = false;
                continue;
            };
            let Some(waker) = &slot.waker else {
                debug_assert!(false, "a future without a waker");
                guard.armed = false;
                continue;
            };
            match future.poll(&mut Context::from_waker(waker)) {
                Poll::Ready(output) => return Poll::Ready(Some(output)),
                Poll::Pending => {
                    set.clock += 1;
                    slot.linked = set.clock;
                    polled += 1;
                    yielded += usize::from(slot.node.as_ref().is_some_and(|n| n.is_queued()));
                    guard.armed = false;
                    if yielded >= 2 || polled == len {
                        cx.waker().wake_by_ref();
                        return Poll::Pending;
                    }
                }
            }
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.len, Some(self.len))
    }
}

impl<F> Drop for FuturesUnordered<F> {
    fn drop(&mut self) {
        // The order costs a sort here rather than a linked list that every
        // poll would have to maintain.
        let mut left: Vec<(u64, usize)> = Vec::with_capacity(self.len);
        if self.len > 0 {
            let live = self.slots.iter().enumerate().filter(|(_, s)| s.linked > 0);
            left.extend(live.map(|(i, s)| (s.linked, i)));
            left.sort_unstable();
        }
        for (_, i) in left.into_iter().rev() {
            self.release(i);
        }
        self.shared.close();
    }
}

impl<F> Default for FuturesUnordered<F> {
    fn default() -> Self {
        Self::new()
    }
}

impl<F> fmt::Debug for FuturesUnordered<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FuturesUnordered")
            .field("len", &self.len)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // spec: none
    // std, core/src/future/future.rs, `Future::poll`: poll "should only be
    // called when the future indicates that it is ready to make progress".
    // A thread that wakes a future marks its node first and queues it later;
    // the future may complete and its slot be used again in between. No test
    // can stop a thread there, so the late entry is made by hand.
    #[test]
    fn a_late_entry_for_an_earlier_future_polls_nobody() {
        let polls = std::cell::Cell::new(0);
        let mut set = FuturesUnordered::new();
        set.push(std::future::poll_fn(|_| {
            polls.set(polls.get() + 1);
            Poll::<()>::Pending
        }));
        let mut cx = Context::from_waker(Waker::noop());
        for _ in 0..2 {
            assert!(Pin::new(&mut set).poll_next(&mut cx).is_pending());
        }
        assert_eq!(polls.get(), 1);
        let earlier = Arc::new(Node::new(set.shared.clone(), 0, u64::MAX));
        Waker::from(earlier).wake();
        assert!(Pin::new(&mut set).poll_next(&mut cx).is_pending());
        assert_eq!(polls.get(), 1);
    }
}
