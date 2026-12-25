//! `fsfast_core::sync` against the documented behaviour of `parking_lot`
//! 0.12, which it replaces, and where it can be compared, against the crate.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use fsfast_core::sync::{ForkMutex, Mutex, RwLock};

/// Runs `body` on another thread; `None` if it takes longer than 5 s (the
/// thread is then left behind).
fn within_5s<T: Send + 'static>(body: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || tx.send(body()));
    rx.recv_timeout(Duration::from_secs(5)).ok()
}

// spec: none
// parking_lot's documentation, "Differences from the standard library
// Mutex": "No poisoning, the lock is released normally on panic."
#[test]
fn a_panic_releases_the_lock_and_keeps_the_value() {
    let mut mutex = Mutex::new(1);
    let mut rwlock = RwLock::new(1);
    catch_unwind(AssertUnwindSafe(|| {
        let (mut a, mut b) = (mutex.lock(), rwlock.write());
        (*a, *b) = (2, 2);
        panic!("while both are held");
    }))
    .unwrap_err();
    assert_eq!(*mutex.lock(), 2);
    assert_eq!(mutex.try_lock().map(|g| *g), Some(2));
    assert_eq!(*rwlock.read(), 2);
    *rwlock.write() += 1;
    assert_eq!(*rwlock.get_mut(), 3);
    assert_eq!(*mutex.get_mut(), 2);
    assert_eq!(
        format!("{mutex:?} {rwlock:?}"),
        "Mutex { data: 2 } RwLock { data: 3 }"
    );
    assert_eq!((mutex.into_inner(), rwlock.into_inner()), (2, 3));
}

// spec: none
// std's `Mutex::try_lock` and `RwLock::read`: exclusion, and shared readers.
#[test]
fn locks_exclude_and_readers_share() {
    let mutex = Mutex::new(());
    let held = mutex.lock();
    assert!(mutex.try_lock().is_none());
    drop(held);
    assert!(mutex.try_lock().is_some());

    static COUNT: Mutex<u32> = Mutex::new(0);
    static SUM: RwLock<u32> = RwLock::new(0);
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                for _ in 0..1000 {
                    // Not one step: lost updates show without exclusion.
                    let mut n = COUNT.lock();
                    *n = std::hint::black_box(*n) + 1;
                    drop(n);
                    let mut n = SUM.write();
                    *n = std::hint::black_box(*n) + 1;
                }
            });
        }
    });
    assert_eq!((*COUNT.lock(), *SUM.read()), (4000, 4000));

    // Two readers at once: each waits for the other inside the lock.
    let lock = Arc::new(RwLock::new(5));
    let both = Arc::new(std::sync::Barrier::new(2));
    let read = move |lock: Arc<RwLock<i32>>, both: Arc<std::sync::Barrier>| {
        let value = lock.read();
        both.wait();
        *value
    };
    let other = {
        let (lock, both) = (lock.clone(), both.clone());
        std::thread::spawn(move || read(lock, both))
    };
    assert_eq!(within_5s(move || read(lock, both)), Some(5));
    assert_eq!(other.join().unwrap(), 5);
}

// spec: none
// The oracle is parking_lot: a struct with a lock has a derived `Debug`, and
// its text must neither change nor wait for the lock.
#[test]
fn debug_text_is_that_of_parking_lot() {
    let (ours, old) = (Mutex::new("x"), parking_lot::Mutex::new("x"));
    assert_eq!(format!("{ours:?} {ours:#?}"), format!("{old:?} {old:#?}"));
    let _held = (ours.lock(), old.lock());
    assert_eq!(format!("{ours:?} {ours:#?}"), format!("{old:?} {old:#?}"));

    let (ours, old) = (RwLock::new("x"), parking_lot::RwLock::new("x"));
    let read = (ours.read(), old.read());
    assert_eq!(format!("{ours:?} {ours:#?}"), format!("{old:?} {old:#?}"));
    drop(read);
    let _held = (ours.write(), old.write());
    assert_eq!(format!("{ours:?} {ours:#?}"), format!("{old:?} {old:#?}"));

    let fork = ForkMutex::new("x");
    assert_eq!(format!("{fork:?}"), "Mutex { data: \"x\" }");
}

/// Locks on a thread that ends without unlocking: what a forked child finds
/// where a thread of the parent held the lock (POSIX, `fork()`: the child
/// has one thread, a copy of the caller, and the parent's locked mutexes).
fn hold_and_vanish<T: Default + Send + 'static>(
    mutex: &Arc<ForkMutex<T>>,
    change: impl FnOnce(&mut T) + Send + 'static,
) {
    let mutex = mutex.clone();
    std::thread::spawn(move || {
        let mut guard = mutex.lock();
        change(&mut guard);
        std::mem::forget(guard);
    })
    .join()
    .unwrap();
}

/// Counts drops of the values that are not the default one.
#[derive(Default)]
struct Counted(Option<Arc<AtomicUsize>>);

impl Drop for Counted {
    fn drop(&mut self) {
        if let Some(drops) = &self.0 {
            drops.fetch_add(1, Ordering::Relaxed);
        }
    }
}

// spec: none
// Own rule (docs of `ForkMutex`), simulated without a fork: the plan's test
// 5 with a real one belongs to the migration, where the callers are.
#[test]
fn a_lock_held_by_a_vanished_thread_is_replaced() {
    let mutex = Arc::new(ForkMutex::new(7));
    assert!(!mutex.renew_if_held(), "free: nothing to do");
    assert_eq!(*mutex.lock(), 7, "and the value stays");

    // Three generations of children.
    for _ in 0..3 {
        hold_and_vanish(&mutex, |v| *v = 99);
        assert!(mutex.renew_if_held());
        assert!(!mutex.renew_if_held(), "once is enough");
        let m = mutex.clone();
        let got = within_5s(move || {
            *m.lock() += 1;
            *m.lock()
        });
        assert_eq!(got, Some(1), "a new lock around the default value");
        // It excludes as any other.
        let held = mutex.lock();
        assert_eq!(format!("{mutex:?}"), "Mutex { data: <locked> }");
        drop(held);
        *mutex.lock() = 5;
    }
}

// spec: none
// Own rule: the value a vanished thread may have left half-changed is never
// dropped, since dropping reads it. The one after it is.
#[test]
fn an_abandoned_value_is_not_dropped() {
    let drops = Arc::new(AtomicUsize::new(0));
    let value = || Counted(Some(drops.clone()));

    drop(ForkMutex::new(value()));
    assert_eq!(
        drops.swap(0, Ordering::Relaxed),
        1,
        "never renewed: dropped"
    );

    let mutex = Arc::new(ForkMutex::new(value()));
    hold_and_vanish(&mutex, |_| ());
    assert!(mutex.renew_if_held());
    assert_eq!(drops.load(Ordering::Relaxed), 0);
    *mutex.lock() = value();
    drop(mutex);
    assert_eq!(drops.load(Ordering::Relaxed), 1, "only the new value");
}

// spec: none
// Own rule: without `renew_if_held` nothing is taken over.
#[test]
fn a_held_lock_is_not_taken_over_by_locking() {
    let mutex = Arc::new(ForkMutex::new(0));
    hold_and_vanish(&mutex, |_| ());
    assert_eq!(within_5s(move || *mutex.lock()), None);
}
