//! Locks without poisoning, over std's: what `parking_lot` gave us.
//!
//! * [`Mutex`] and [`RwLock`]: std's locks whose `lock`, `read` and `write`
//!   return the guard itself. A panic while a guard is held releases the
//!   lock and leaves the value as it was at the panic, as with
//!   `parking_lot`; std's poison flag is ignored. Code that must not show a
//!   half-made change to the next holder has to order its writes for that.
//! * [`ForkMutex`]: a mutex whose value can be given up and replaced in a
//!   forked child that inherited it locked.
//!
//! What std and `parking_lot` promise about order:
//!
//! * Neither lock is fair, and std promises nothing. `parking_lot` hands the
//!   lock to a waiter about every 0.5 ms ("eventual fairness"); std's mutex
//!   does not, so a thread that unlocks and locks again in a tight loop can
//!   keep others waiting for longer.
//! * A thread must not take a lock it already holds, a read lock included:
//!   with a writer waiting in between, the second `read` waits for the
//!   writer and the writer for the first. This holds for both.
//!
//! **Fork.** A lock another thread held at `fork()` stays locked in the
//! child, because that thread does not exist there. That is the same with
//! both; [`ForkMutex`] is for the locks where it matters.

#![forbid(unsafe_code)]
#![deny(
    missing_docs,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing
)]

use std::fmt;
use std::sync::{OnceLock, PoisonError, TryLockError};

pub use std::sync::{MutexGuard, RwLockReadGuard, RwLockWriteGuard};

/// [`std::sync::Mutex`] without poisoning.
#[derive(Default)]
pub struct Mutex<T: ?Sized>(std::sync::Mutex<T>);

impl<T> Mutex<T> {
    /// A mutex holding `value`.
    #[inline]
    pub const fn new(value: T) -> Self {
        Mutex(std::sync::Mutex::new(value))
    }

    /// The value, without the lock.
    #[inline]
    pub fn into_inner(self) -> T {
        self.0.into_inner().unwrap_or_else(PoisonError::into_inner)
    }
}

impl<T: ?Sized> Mutex<T> {
    /// Lock, waiting for other threads. Never returns (or panics) when the
    /// calling thread already holds the lock.
    #[inline]
    pub fn lock(&self) -> MutexGuard<'_, T> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Lock if nobody holds the lock.
    #[inline]
    pub fn try_lock(&self) -> Option<MutexGuard<'_, T>> {
        match self.0.try_lock() {
            Ok(guard) => Some(guard),
            Err(TryLockError::Poisoned(e)) => Some(e.into_inner()),
            Err(TryLockError::WouldBlock) => None,
        }
    }

    /// The value, without locking: the borrow is exclusive.
    #[inline]
    pub fn get_mut(&mut self) -> &mut T {
        self.0.get_mut().unwrap_or_else(PoisonError::into_inner)
    }
}

impl<T: ?Sized + fmt::Debug> fmt::Debug for Mutex<T> {
    /// As `parking_lot`: the value if the lock is free, else `<locked>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut out = f.debug_struct("Mutex");
        match self.try_lock() {
            Some(guard) => out.field("data", &&*guard),
            None => out.field("data", &format_args!("<locked>")),
        }
        .finish()
    }
}

/// [`std::sync::RwLock`] without poisoning.
#[derive(Default)]
pub struct RwLock<T: ?Sized>(std::sync::RwLock<T>);

impl<T> RwLock<T> {
    /// A lock holding `value`.
    #[inline]
    pub const fn new(value: T) -> Self {
        RwLock(std::sync::RwLock::new(value))
    }

    /// The value, without the lock.
    #[inline]
    pub fn into_inner(self) -> T {
        self.0.into_inner().unwrap_or_else(PoisonError::into_inner)
    }
}

impl<T: ?Sized> RwLock<T> {
    /// Lock for reading, shared with other readers. A thread that already
    /// holds the lock in any way must not call this (module docs).
    #[inline]
    pub fn read(&self) -> RwLockReadGuard<'_, T> {
        self.0.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// Lock for writing.
    #[inline]
    pub fn write(&self) -> RwLockWriteGuard<'_, T> {
        self.0.write().unwrap_or_else(PoisonError::into_inner)
    }

    /// The value, without locking: the borrow is exclusive.
    #[inline]
    pub fn get_mut(&mut self) -> &mut T {
        self.0.get_mut().unwrap_or_else(PoisonError::into_inner)
    }
}

impl<T: ?Sized + fmt::Debug> fmt::Debug for RwLock<T> {
    /// As `parking_lot`: the value if no writer holds the lock, else
    /// `<locked>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut out = f.debug_struct("RwLock");
        match self.0.try_read() {
            Ok(guard) => out.field("data", &&*guard),
            Err(TryLockError::Poisoned(e)) => out.field("data", &&*e.into_inner()),
            Err(TryLockError::WouldBlock) => out.field("data", &format_args!("<locked>")),
        }
        .finish()
    }
}

/// A [`Mutex`] that a forked child can use although a thread of the parent
/// held it at the fork, at the price of the value.
///
/// The child calls [`ForkMutex::renew_if_held`] once, before it starts a
/// thread. If the lock is held, its holder does not exist in the child, and
/// the value may be half-changed: the lock and the value are left as they
/// are, never read and never dropped (their memory leaks), and every later
/// [`ForkMutex::lock`] uses a new lock around `T::default()`. If the lock
/// is free, nothing happens and the value is kept.
///
/// This replaces `parking_lot`'s `force_unlock` without `unsafe`. It costs
/// one atomic load per `lock`, plus one per earlier renewal (a child of a
/// child). For a value that must survive in the child, this type is no help:
/// safe code cannot reach a value whose lock is held.
#[derive(Default)]
pub struct ForkMutex<T: Default> {
    lock: Mutex<T>,
    /// The lock to use instead, once this one was given up. Set only in a
    /// forked child that has one thread, so no fork can find it half set.
    next: OnceLock<Box<ForkMutex<T>>>,
}

impl<T: Default> ForkMutex<T> {
    /// A mutex holding `value`.
    pub const fn new(value: T) -> Self {
        ForkMutex {
            lock: Mutex::new(value),
            next: OnceLock::new(),
        }
    }

    /// The lock in use: the last of the chain.
    #[inline]
    fn current(&self) -> &Self {
        let mut at = self;
        while let Some(next) = at.next.get() {
            at = next;
        }
        at
    }

    /// Lock, waiting for other threads.
    #[inline]
    pub fn lock(&self) -> MutexGuard<'_, T> {
        self.current().lock.lock()
    }

    /// In a forked child, before it starts another thread: if the lock is
    /// held, replace it and its value (type docs). Returns whether it did.
    ///
    /// Elsewhere this is a mistake, but not a memory error: while a live
    /// thread holds the lock, that thread goes on with the old value and
    /// everybody else gets the new one.
    pub fn renew_if_held(&self) -> bool {
        let current = self.current();
        if current.lock.try_lock().is_some() {
            return false;
        }
        current.next.set(Box::default()).is_ok()
    }
}

impl<T: Default> Drop for ForkMutex<T> {
    fn drop(&mut self) {
        if self.next.get().is_some() {
            // The value may be half-changed. Moving it out copies its bytes
            // and does not follow them; dropping it would.
            std::mem::forget(std::mem::take(self.lock.get_mut()));
        }
    }
}

impl<T: Default + fmt::Debug> fmt::Debug for ForkMutex<T> {
    /// As [`Mutex`], for the lock in use.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.current().lock.fmt(f)
    }
}
