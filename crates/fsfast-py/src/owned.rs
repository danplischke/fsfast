//! [`OwnedMutex`]: a mutex that knows which thread holds it.
//!
//! File objects hold their state lock while an operation runs detached, and
//! the sync bridge re-attaches every 100 ms on that same thread to run
//! Python signal handlers. A handler that touches the same file (`f.tell()`,
//! `f.close()`, ...) would then wait for a lock its own thread holds: a
//! deadlock nothing can interrupt, since signal checks stop while it waits.
//! [`OwnedMutex::held_by_current_thread`] lets callers detect that case
//! before waiting and raise instead, as CPython's buffered files do
//! (`RuntimeError: reentrant call inside ...`).
//!
//! **Fork.** The lock can also be held across `fork()` by a parent thread
//! parked in an operation (the state lock is held across awaits). That
//! thread does not exist in the child, so the lock would never be released
//! there (finding F-p1-015). The owner therefore records the
//! [`fork_generation`] it locked in, and a lock attempt in a later
//! generation takes over a lock whose owner is from an earlier one: it
//! force-unlocks it once and then locks normally. This is sound because
//! the dead owner's guard is never dropped (its thread is gone) and the
//! state is consistent: callers mutate the protected state only while
//! attached to the interpreter (no fork can happen then) or inside the fork
//! gate ([`crate::gate`]), so at the fork the owner was parked between
//! polls, which is the state a cancelled operation leaves (file objects are
//! cancel-safe: Ctrl-C does the same).
//!
//! Residual windows (documented, not handled): a parent thread forked
//! between acquiring the inner mutex and recording itself as owner, or
//! between clearing the owner and unlocking, leaves a lock with no
//! recorded owner, which the child cannot tell from a live child thread's
//! lock; those windows are a few instructions long.

use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::{Mutex, MutexGuard};

use crate::runtime::fork_generation;

/// No thread (thread ids start at 1).
const NOBODY: u64 = 0;

/// Bits of an owner token holding the thread id; the bits above hold the
/// (truncated) fork generation the lock was taken in.
const TID_BITS: u32 = 40;
const TID_MASK: u64 = (1 << TID_BITS) - 1;

/// The owner token of thread `tid` locking in fork generation `generation`.
/// Generations only need to differ between a parent and its child, so the
/// truncation of the generation to 24 bits is harmless.
fn token(tid: u64, generation: u64) -> u64 {
    (generation << TID_BITS) | (tid & TID_MASK)
}

/// A small, process-unique id for the current thread.
fn current_thread() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    thread_local! {
        static ID: u64 = NEXT.fetch_add(1, Ordering::Relaxed);
    }
    // During thread-local teardown no id is available; such a thread
    // cannot be inside a file operation, so "nobody" is never a false
    // match for a reentrancy check (and it is never stored as an owner by
    // a live operation of another thread).
    ID.try_with(|id| *id).unwrap_or(u64::MAX)
}

/// A [`parking_lot::Mutex`] that records the thread holding it.
///
/// In `sim` builds every acquisition is also reported to the lock checker
/// (`fsfast_sim::lockcheck`): a self-acquire, a wait for a lock inherited
/// across `fork()` from a parent thread, a lock-order inversion or a
/// blocking acquire with the interpreter lock held is reported with both
/// stacks instead of hanging.
pub(crate) struct OwnedMutex<T> {
    inner: Mutex<T>,
    /// [`token`] of the holder, or [`NOBODY`]. Set right after acquiring
    /// and cleared right before releasing, so a token of an earlier fork
    /// generation implies that the inner mutex is locked by a parent
    /// thread (see the module docs).
    owner: AtomicU64,
    #[cfg(feature = "sim")]
    check: u64,
}

/// Guard of an [`OwnedMutex`]; clears the owner when dropped.
pub(crate) struct OwnedGuard<'a, T> {
    guard: MutexGuard<'a, T>,
    owner: &'a AtomicU64,
    #[cfg(feature = "sim")]
    check: u64,
}

impl<T> OwnedMutex<T> {
    pub(crate) fn new(value: T) -> Self {
        OwnedMutex {
            inner: Mutex::new(value),
            owner: AtomicU64::new(NOBODY),
            #[cfg(feature = "sim")]
            check: fsfast_sim::lockcheck::register("py.file.state"),
        }
    }

    /// Whether the calling thread holds the lock (an outer frame of this
    /// thread is inside an operation). Only the holder ever stores its own
    /// id, and it clears it before unlocking, so a `true` here is exact.
    pub(crate) fn held_by_current_thread(&self) -> bool {
        self.owner.load(Ordering::Relaxed) == token(current_thread(), fork_generation())
    }

    /// In fork generation `generation`, take over a lock still held by a
    /// thread of an earlier generation (a parent thread, which does not
    /// exist in this forked child). At most one caller wins the takeover.
    fn recover_inherited(&self, generation: u64) {
        let cur = self.owner.load(Ordering::Acquire);
        if cur == NOBODY || cur >> TID_BITS == token(0, generation) >> TID_BITS {
            return;
        }
        if cur & TID_MASK == current_thread() & TID_MASK {
            // Held by this very thread before the fork (an outer frame of
            // the forking thread): not a dead owner.
            return;
        }
        if self
            .owner
            .compare_exchange(cur, NOBODY, Ordering::AcqRel, Ordering::Relaxed)
            .is_err()
        {
            return; // another thread of this child took it over first
        }
        tracing::debug!("fsfast: file state lock inherited across fork taken over");
        // SAFETY: the owner token is from an earlier fork generation, so the
        // inner mutex was locked by a thread of the parent process, and the
        // owner is cleared before unlocking, so it is still locked. That
        // thread does not exist in this child: its guard will never be
        // dropped or used, i.e. it is leaked, which is exactly the
        // precondition of `force_unlock`. The compare-exchange above makes
        // this the only caller to unlock it; no live thread can hold the
        // inner lock meanwhile (it is locked by the dead owner). The data
        // is consistent (see the module docs).
        unsafe { self.inner.force_unlock() };
        #[cfg(feature = "sim")]
        fsfast_sim::lockcheck::released(self.check);
    }

    fn guard<'a>(&'a self, guard: MutexGuard<'a, T>, generation: u64) -> OwnedGuard<'a, T> {
        self.owner
            .store(token(current_thread(), generation), Ordering::Relaxed);
        OwnedGuard {
            guard,
            owner: &self.owner,
            #[cfg(feature = "sim")]
            check: self.check,
        }
    }

    /// Lock without blocking.
    pub(crate) fn try_lock(&self) -> Option<OwnedGuard<'_, T>> {
        self.try_lock_in(fork_generation())
    }

    /// [`OwnedMutex::try_lock`] in fork generation `generation`.
    fn try_lock_in(&self, generation: u64) -> Option<OwnedGuard<'_, T>> {
        self.recover_inherited(generation);
        #[cfg(feature = "sim")]
        fsfast_sim::lockcheck::before_acquire(self.check, false, false);
        let g = self.inner.try_lock()?;
        #[cfg(feature = "sim")]
        fsfast_sim::lockcheck::acquired(self.check, false);
        Some(self.guard(g, generation))
    }

    /// Lock, waiting for other threads. Callers check
    /// [`OwnedMutex::held_by_current_thread`] first: waiting for a lock this
    /// thread holds never returns.
    pub(crate) fn lock(&self) -> OwnedGuard<'_, T> {
        self.lock_in(fork_generation())
    }

    /// [`OwnedMutex::lock`] in fork generation `generation`.
    fn lock_in(&self, generation: u64) -> OwnedGuard<'_, T> {
        self.recover_inherited(generation);
        #[cfg(feature = "sim")]
        fsfast_sim::lockcheck::before_acquire(self.check, true, crate::sim::gil_held());
        debug_assert!(!self.held_by_current_thread(), "reentrant lock");
        let g = self.inner.lock();
        #[cfg(feature = "sim")]
        fsfast_sim::lockcheck::acquired(self.check, true);
        self.guard(g, generation)
    }

    /// Mutable access without locking (exclusive borrow).
    pub(crate) fn get_mut(&mut self) -> &mut T {
        self.inner.get_mut()
    }
}

impl<T> Drop for OwnedGuard<'_, T> {
    fn drop(&mut self) {
        self.owner.store(NOBODY, Ordering::Relaxed);
        #[cfg(feature = "sim")]
        fsfast_sim::lockcheck::released(self.check);
    }
}

#[cfg(feature = "sim")]
impl<T> Drop for OwnedMutex<T> {
    fn drop(&mut self) {
        fsfast_sim::lockcheck::unregister(self.check);
    }
}

impl<T> Deref for OwnedGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.guard
    }
}

impl<T> DerefMut for OwnedGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.guard
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_is_tracked_per_thread() {
        let m = std::sync::Arc::new(OwnedMutex::new(1));
        assert!(!m.held_by_current_thread());
        let g = m.lock();
        assert!(m.held_by_current_thread());
        let m2 = m.clone();
        let other = std::thread::spawn(move || m2.held_by_current_thread())
            .join()
            .unwrap();
        assert!(!other, "another thread does not hold it");
        assert!(m.try_lock().is_none());
        drop(g);
        assert!(!m.held_by_current_thread());
        let g = m.try_lock().expect("free");
        assert_eq!(*g, 1);
        assert!(m.held_by_current_thread());
    }

    /// Lock `m` on a thread that then disappears without releasing it, the
    /// way a parent thread parked in an operation looks to a forked child.
    fn hold_and_vanish(m: &std::sync::Arc<OwnedMutex<u32>>, generation: u64) {
        let m = m.clone();
        std::thread::spawn(move || std::mem::forget(m.lock_in(generation)))
            .join()
            .unwrap();
    }

    /// Run `f` on another thread; `None` if it did not finish within 5 s
    /// (the thread is then left blocked).
    fn within_5s<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(f());
        });
        rx.recv_timeout(std::time::Duration::from_secs(5)).ok()
    }

    /// F-p1-015: a forked child's lock attempt must not wait forever for a
    /// lock held by a parent thread (which does not exist in the child).
    #[test]
    fn lock_held_by_a_parent_thread_is_taken_over_after_fork() {
        let m = std::sync::Arc::new(OwnedMutex::new(7u32));
        hold_and_vanish(&m, 1);
        let m2 = m.clone();
        let got = within_5s(move || {
            let mut g = m2.lock_in(2);
            *g += 1;
            *g
        });
        assert_eq!(
            got,
            Some(8),
            "child waited for a lock of a dead parent thread"
        );
        // Taken over once: the lock works normally afterwards.
        let g = m.try_lock_in(2).expect("free again");
        assert_eq!(*g, 8);
        assert!(m.try_lock_in(2).is_none(), "held by a live owner");
        drop(g);

        // `try_lock` takes over too.
        let m = std::sync::Arc::new(OwnedMutex::new(1u32));
        hold_and_vanish(&m, 5);
        assert_eq!(m.try_lock_in(6).map(|g| *g), Some(1));
    }

    /// Without a fork in between, a lock held by another thread is never
    /// taken over.
    #[test]
    fn lock_held_in_the_same_generation_is_not_taken_over() {
        let m = std::sync::Arc::new(OwnedMutex::new(0u32));
        hold_and_vanish(&m, 3);
        assert!(m.try_lock_in(3).is_none());
        let m2 = m.clone();
        assert_eq!(within_5s(move || *m2.lock_in(3)), None);
    }
}
