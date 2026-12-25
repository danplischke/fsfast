//! [`Generations`]: one value per fork generation, read without a lock and
//! never left locked in a forked child (`docs/phases/dependencies-plan.md`,
//! step 1.9).
//!
//! The runtime of the process and the backend instance of a filesystem are
//! made once and replaced only in a forked child, where the parent's cannot
//! be used. So a value is never swapped out: the one of each generation is
//! appended to a list, and what a child inherited stays in front of its own.
//!
//! * **Reading** is one atomic load per value in the list, nearly always one.
//!   It never waits, whatever another thread was doing at the fork.
//! * **Appending** takes [`APPENDING`], for the few instructions that link the
//!   new value in (values are made before). A child that inherited that lock,
//!   or a half-made link, from a thread that does not exist there would wait
//!   for ever. So a thread that forks takes the lock itself
//!   ([`before_fork`]) and releases it on both sides ([`after_fork`]). The
//!   callers are `pthread_atfork` handlers, which the C library runs for every
//!   `fork()`. Python's own hooks would not do: "`fork` calls made by
//!   third-party C code may not call those functions" (Python's documentation
//!   of `os.register_at_fork`).

use std::cell::Cell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::gate::Backoff;

/// Set while a value is linked into any list of the process.
///
/// A flag and not a [`std::sync::Mutex`], because the child of a fork releases
/// it: there, before `fork()` returns, only async-signal-safe operations are
/// allowed. Storing a lock-free atomic is one; unlocking a mutex is not known
/// to be.
static APPENDING: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// Whether this thread took [`APPENDING`] to fork.
    static FORKING: Cell<bool> = const { Cell::new(false) };
}

/// [`APPENDING`] taken; released on drop.
struct Appending;

impl Appending {
    /// The wait is short: whoever holds the flag neither makes a value, nor
    /// waits, nor needs the interpreter.
    fn take() -> Self {
        let mut backoff = Backoff::new();
        // Acquire pairs with the Release of `release`: what the last holder
        // linked in is visible here, and so in a child forked from here.
        while APPENDING
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            backoff.wait();
        }
        Appending
    }

    fn release() {
        APPENDING.store(false, Ordering::Release);
    }
}

impl Drop for Appending {
    fn drop(&mut self) {
        Appending::release();
    }
}

/// Before `fork()`, on the thread that calls it: wait until no value is being
/// linked in, and let none start.
pub(crate) fn before_fork() {
    std::mem::forget(Appending::take());
    FORKING.with(|f| f.set(true));
}

/// After `fork()`, in the parent and in the child, on the thread that called
/// it (the only one in the child). Does nothing if that thread did not go
/// through [`before_fork`].
pub(crate) fn after_fork() {
    if FORKING.with(|f| f.replace(false)) {
        Appending::release();
    }
}

struct Node<T> {
    generation: u64,
    value: T,
    next: OnceLock<Box<Node<T>>>,
}

/// Values by fork generation (see the module documentation).
pub(crate) struct Generations<T> {
    first: OnceLock<Box<Node<T>>>,
}

impl<T> Generations<T> {
    /// No value yet.
    pub(crate) const fn new() -> Self {
        Generations {
            first: OnceLock::new(),
        }
    }

    /// The value of `generation`, if it was made.
    pub(crate) fn get(&self, generation: u64) -> Option<&T> {
        self.find(generation).ok()
    }

    /// The oldest value, whatever its generation.
    pub(crate) fn first(&self) -> Option<&T> {
        self.first.get().map(|node| &node.value)
    }

    /// Append the value of `generation`. If another thread was first, its
    /// value stays, and the second item is ours back.
    pub(crate) fn insert(&self, generation: u64, value: T) -> (&T, Option<T>) {
        let node = Box::new(Node {
            generation,
            value,
            next: OnceLock::new(),
        });
        let _guard = Appending::take();
        match self.find(generation) {
            Ok(theirs) => (theirs, Some(node.value)),
            // The lock makes this the end of the list until `node` is in.
            Err(end) => (&end.get_or_init(|| node).value, None),
        }
    }

    /// The value of `generation`, or the empty link at the end of the list.
    fn find(&self, generation: u64) -> Result<&T, &OnceLock<Box<Node<T>>>> {
        let mut link = &self.first;
        while let Some(node) = link.get() {
            if node.generation == generation {
                return Ok(&node.value);
            }
            link = &node.next;
        }
        Err(link)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // spec: none
    // What `runtime()` and `FsInner::slot` rely on.
    #[test]
    fn values_stay_and_the_first_insert_wins() {
        let list = Generations::new();
        assert!(list.get(0).is_none() && list.first().is_none());
        assert_eq!(list.insert(3, "a"), (&"a", None));
        assert_eq!(list.insert(3, "b"), (&"a", Some("b")));
        // Generations that never made a value are simply missing.
        assert_eq!(list.insert(7, "c"), (&"c", None));
        assert_eq!(
            (list.get(3), list.get(5), list.get(7)),
            (Some(&"a"), None, Some(&"c"))
        );
        assert_eq!(list.first(), Some(&"a"));
    }

    // spec: none
    // As above (`std::sync::OnceLock`: the first value stays): every thread that asks for a generation gets the same value.
    #[test]
    fn threads_agree_on_the_value() {
        for _ in 0..200 {
            let list = Generations::new();
            let start = std::sync::Barrier::new(4);
            let seen: Vec<usize> = std::thread::scope(|s| {
                let ask = |me: usize| {
                    start.wait();
                    let _ = list.insert(1, me);
                    *list.get(1).unwrap()
                };
                let ts: Vec<_> = (0..4).map(|i| s.spawn(move || ask(i))).collect();
                ts.into_iter().map(|t| t.join().unwrap()).collect()
            });
            assert!(seen.iter().all(|v| *v == seen[0]), "{seen:?}");
        }
    }

    /// Wait for `pid` for at most `limit`; a child still running then is
    /// killed. Its wait status, or `None` for a killed one.
    #[cfg(unix)]
    fn wait_or_kill(pid: libc::pid_t, limit: std::time::Duration) -> Option<libc::c_int> {
        let end = std::time::Instant::now() + limit;
        let mut status = 0;
        loop {
            // SAFETY: waits for a child of this process that was not waited
            // for yet; `status` is valid.
            let got = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
            assert!(got >= 0, "waitpid failed");
            if got == pid {
                return Some(status);
            }
            if std::time::Instant::now() >= end {
                // SAFETY: as above; the child exists until it is waited for.
                unsafe {
                    libc::kill(pid, libc::SIGKILL);
                    libc::waitpid(pid, &mut status, 0);
                }
                return None;
            }
            std::thread::sleep(std::time::Duration::from_micros(200));
        }
    }

    // spec: none
    // The invariant of docs/phases/dependencies-plan.md, step 1.9 (POSIX
    // leaves more than this open: a child of a threaded process may only call
    // async-signal-safe functions until it calls `exec`): a child
    // forked at any moment, by a plain `fork()` that no hook of Python sees,
    // finds the inherited value and can append its own. Threads append to the
    // very list the child uses, so a fork without the lock leaves it locked,
    // or a link half made, in a good part of the children.
    #[cfg(unix)]
    #[test]
    fn a_child_forked_while_threads_append_can_read_and_append() {
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

        crate::runtime::watch_forks();
        // A parent whose own lock was not released hangs too: end it.
        let (finished, watched) = std::sync::mpsc::channel::<()>();
        std::thread::spawn(move || {
            let limit = std::time::Duration::from_secs(120);
            if watched.recv_timeout(limit) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
                eprintln!("the forking process hangs");
                std::process::abort();
            }
        });
        for round in 0..20 {
            let list = Generations::new();
            list.insert(0, 0);
            let next = AtomicU64::new(1);
            let stop = AtomicBool::new(false);
            let hung = std::thread::scope(|s| {
                for _ in 0..3 {
                    s.spawn(|| {
                        while !stop.load(Ordering::Relaxed) {
                            // Short lists: the threads are to be in `insert`,
                            // not on the way to the end.
                            let g = next.fetch_add(1, Ordering::Relaxed) % 200;
                            let (value, _) = list.insert(g, g);
                            assert_eq!(*value, g);
                            assert_eq!(list.get(0), Some(&0));
                        }
                    });
                }
                let mut hung = 0;
                for _ in 0..25 {
                    // SAFETY: the child calls what a child of `runtime()`
                    // calls (allocating, which the C libraries we support
                    // allow after `fork`) and ends with `_exit`.
                    let pid = unsafe { libc::fork() };
                    assert!(pid >= 0, "fork failed");
                    if pid == 0 {
                        let read = list.get(0) == Some(&0);
                        let (mine, back) = list.insert(1000, 1000);
                        let made = (*mine, back) == (1000, None);
                        let ok = read && made && list.get(1000) == Some(&1000);
                        // SAFETY: async-signal-safe; ends the child.
                        unsafe { libc::_exit(i32::from(!ok)) };
                    }
                    match wait_or_kill(pid, std::time::Duration::from_secs(10)) {
                        Some(status) => assert_eq!(status, 0, "round {round}"),
                        None => {
                            hung += 1;
                            break;
                        }
                    }
                }
                stop.store(true, Ordering::Relaxed);
                hung
            });
            assert_eq!(hung, 0, "a forked child hung in round {round}");
        }
        drop(finished);
    }
}
