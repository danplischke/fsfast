//! Accounting core of the [`MemoryBudget`](crate::budget::MemoryBudget):
//! the elastic semaphore, the capacity and its resize, and the
//! resize-aware wait.
//!
//! `budget.rs` keeps the public type, the guards and the peak gauge; this
//! file holds every operation on the shared counters, in byte counts rather
//! than guards, so a model can drive it from several threads.
//!
//! Invariant (once concurrent updates have settled):
//! `raw_available + held - debt == capacity`.
//!
//! Self-contained (see `sm/mod.rs`): `crates/fsfast-models` includes this
//! file with the atomics, the mutex, `Notify` and the elastic semaphore
//! rewritten to the model checkers' versions.

use std::sync::atomic::{AtomicUsize, Ordering};

use parking_lot::Mutex;
use tokio::sync::Notify;

use crate::elastic::{ElasticSemaphore, MAX_PERMITS};

/// The most a tokio semaphore grants at once.
pub(crate) const CHUNK: usize = u32::MAX as usize;

/// See the module docs.
pub(crate) struct BudgetCore {
    sem: ElasticSemaphore,
    capacity: AtomicUsize,
    /// Signalled on resize so waiters re-clamp their request.
    resized: Notify,
    resize_lock: Mutex<()>,
}

impl BudgetCore {
    /// A budget of `bytes` bytes, clamped to `[1, MAX_PERMITS]`.
    pub(crate) fn new(bytes: usize) -> Self {
        let cap = bytes.clamp(1, MAX_PERMITS);
        BudgetCore {
            sem: ElasticSemaphore::new(cap),
            capacity: AtomicUsize::new(cap),
            resized: Notify::new(),
            resize_lock: Mutex::new(()),
        }
    }

    /// Total size in bytes.
    pub(crate) fn capacity(&self) -> usize {
        self.capacity.load(Ordering::Acquire)
    }

    /// Bytes that can be acquired right now.
    pub(crate) fn available(&self) -> usize {
        self.sem.available()
    }

    /// Bytes held (may exceed the capacity while over-committed).
    pub(crate) fn in_use(&self) -> usize {
        // Invariant: raw_available + held - debt == capacity.
        (self.capacity() + self.sem.debt()).saturating_sub(self.sem.raw_available())
    }

    /// Outstanding over-commit (raw: may stand next to idle permits that
    /// settle it at the next acquisition; see [`BudgetCore::overcommit`]).
    /// The models check the invariant with it.
    #[allow(dead_code)]
    pub(crate) fn debt(&self) -> usize {
        self.sem.debt()
    }

    /// Bytes held beyond the capacity right now: the debt net of permits
    /// already returned to the pool.
    pub(crate) fn overcommit(&self) -> usize {
        self.sem.net_debt()
    }

    /// Bytes sitting in the semaphore, not net of debt (the models check
    /// the invariant with it).
    #[allow(dead_code)]
    pub(crate) fn raw_available(&self) -> usize {
        self.sem.raw_available()
    }

    /// Change the capacity (clamped to `[1, MAX_PERMITS]`). Shrinking below
    /// the bytes held takes effect as they are released. Waiters are woken
    /// after the new capacity is stored, so each re-reads it.
    pub(crate) fn resize(&self, bytes: usize) {
        let new = bytes.clamp(1, MAX_PERMITS);
        {
            let _l = self.resize_lock.lock();
            let old = self.capacity.load(Ordering::Acquire);
            if new > old {
                self.sem.give(new - old);
            } else if new < old {
                self.sem.take(old - new);
            }
            self.capacity.store(new, Ordering::Release);
        }
        self.resized.notify_waiters();
    }

    /// Wait until `bytes` (clamped to the capacity) are available and take
    /// them; returns the bytes taken. FIFO-fair and cancellation-safe; a
    /// resize restarts the wait only when the clamped request changes.
    pub(crate) async fn acquire(&self, bytes: usize) -> usize {
        loop {
            // Registered before the capacity is read, so a resize after
            // the read wakes this waiter.
            let resized = self.resized.notified();
            tokio::pin!(resized);
            resized.as_mut().enable();
            let want = bytes.min(self.capacity());
            let acquire = self.acquire_exact(want);
            tokio::pin!(acquire);
            loop {
                tokio::select! {
                    biased;
                    g = &mut acquire => return g,
                    () = &mut resized => {
                        // Re-arm before reading the capacity so that no
                        // resize can slip in between.
                        resized.set(self.resized.notified());
                        resized.as_mut().enable();
                        if bytes.min(self.capacity()) != want {
                            // Restart with the new clamp (dropping
                            // `acquire` returns its partial grant).
                            break;
                        }
                    }
                }
            }
        }
    }

    /// Wait for exactly `want` bytes; returns `want`.
    pub(crate) async fn acquire_exact(&self, want: usize) -> usize {
        // Tokio takes at most `u32::MAX` permits per acquisition. A larger
        // request waits (in FIFO order) for its first `CHUNK` and then takes
        // the remainder as recorded over-commit, repaid before anyone else
        // acquires. Waiting for further chunks while holding the first would
        // be hold-and-wait: a waiter queued in between could deadlock with
        // it.
        let first = want.min(CHUNK);
        self.sem.acquire(first as u32).await;
        if want > first {
            self.sem.take(want - first);
        }
        want
    }

    /// Take `bytes` (clamped to the capacity) if available right now;
    /// returns the bytes taken.
    pub(crate) fn try_acquire(&self, bytes: usize) -> Option<usize> {
        let want = bytes.min(self.capacity());
        if want <= CHUNK {
            return self.sem.try_acquire(want as u32).then_some(want);
        }
        // Never waits, so taking several chunks cannot deadlock; a failure
        // releases the chunks already taken.
        let mut taken = 0;
        while taken < want {
            let c = (want - taken).min(CHUNK);
            if !self.sem.try_acquire(c as u32) {
                self.release(taken);
                return None;
            }
            taken += c;
        }
        Some(taken)
    }

    /// Take `bytes` now, over-committing if necessary (the excess is debt,
    /// repaid from the next releases before anyone else acquires).
    pub(crate) fn force_acquire(&self, bytes: usize) {
        self.sem.take(bytes);
    }

    /// Return `bytes` held.
    pub(crate) fn release(&self, bytes: usize) {
        if bytes > 0 {
            self.sem.give(bytes);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resize_keeps_the_invariant() {
        let b = BudgetCore::new(10);
        assert_eq!(b.try_acquire(6), Some(6));
        b.resize(4);
        assert_eq!((b.capacity(), b.available(), b.in_use()), (4, 0, 6));
        b.release(6);
        assert_eq!((b.available(), b.in_use(), b.debt()), (4, 0, 0));
        b.resize(12);
        assert_eq!(b.available(), 12);
    }

    #[test]
    fn clamps_and_forces() {
        let b = BudgetCore::new(0);
        assert_eq!(b.capacity(), 1);
        assert_eq!(b.try_acquire(100), Some(1), "clamped to the capacity");
        b.force_acquire(5);
        assert_eq!((b.in_use(), b.debt()), (6, 5));
        b.release(6);
        assert_eq!((b.in_use(), b.debt(), b.available()), (0, 0, 1));
    }

    #[tokio::test(start_paused = true)]
    async fn waiter_reclamps_on_shrink() {
        let b = std::sync::Arc::new(BudgetCore::new(4));
        assert_eq!(b.try_acquire(2), Some(2));
        let b2 = b.clone();
        let w = tokio::spawn(async move { b2.acquire(4).await });
        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        b.resize(2);
        b.release(2);
        assert_eq!(w.await.unwrap(), 2);
        b.release(2);
        assert_eq!((b.available(), b.in_use()), (2, 0));
    }
}
