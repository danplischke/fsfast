//! The measuring allocator (`fsfast_testkit::alloc`), installed for real.
//!
//! The sizes are far above anything the harness or `Vec` bookkeeping
//! allocates, and the counters are per thread, so the tests of this binary
//! may run in parallel.

use std::hint::black_box;

use fsfast_testkit::alloc::{HARD_CAP, MeasuringAllocator, installed, measure};

fsfast_testkit::install_measuring_allocator!();

const KIB: usize = 1 << 10;

fn block(len: usize) -> Vec<u8> {
    black_box(Vec::with_capacity(len))
}

// spec: none
// Our own tool: without this the other tests (and every bound that uses
// `measure`) would pass on an allocator nobody installed.
#[test]
fn the_allocator_is_installed_in_this_binary() {
    assert!(installed());
}

// spec: none
// The definition of "peak live bytes" in the module's documentation.
#[test]
fn the_peak_is_what_was_live_at_once_not_the_sum() {
    let ((), peak) = measure(|| {
        for _ in 0..10 {
            drop(block(64 * KIB)); // freed on the same thread each time
        }
    });
    assert_eq!(peak, 64 * KIB);

    let (kept, peak) = measure(|| (block(64 * KIB), block(32 * KIB)));
    assert_eq!(peak, 96 * KIB);
    drop(kept);

    let ((), peak) = measure(|| {
        let a = block(64 * KIB);
        drop(a);
        drop(block(80 * KIB));
    });
    assert_eq!(peak, 80 * KIB, "a freed block no longer counts");
}

// spec: none
// Zeroed allocations take another path through `GlobalAlloc`.
#[test]
fn zeroed_blocks_count_like_others() {
    let (v, peak) = measure(|| black_box(vec![0u8; 100 * KIB]));
    assert_eq!(v.len(), 100 * KIB);
    assert_eq!(peak, 100 * KIB);
}

// spec: none
// The module's documentation: a realloc is charged for both blocks until it
// returns, and for the new one only afterwards.
#[test]
fn a_realloc_is_charged_for_both_blocks_and_then_for_the_new_one() {
    let ((), peak) = measure(|| {
        let mut v = block(64 * KIB);
        v.push(1);
        v.reserve_exact(128 * KIB - v.len());
        assert_eq!(v.capacity(), 128 * KIB);
    });
    assert_eq!(peak, 192 * KIB);

    // After growing (64 -> 128) and shrinking (128 -> 16), 16 KiB are live:
    // had the old sizes stayed charged, the 200 KiB block would peak higher,
    // and had too much been given back, lower.
    let ((), peak) = measure(|| {
        let mut v = block(64 * KIB);
        v.push(1);
        v.reserve_exact(128 * KIB - v.len());
        v.shrink_to(16 * KIB);
        assert_eq!(v.capacity(), 16 * KIB);
        drop(block(200 * KIB));
        drop(v);
    });
    assert_eq!(peak, 216 * KIB);
}

// spec: none
// Counters are per thread; a block allocated outside the call and freed in
// it lowers the count (both stated in the module's documentation).
#[test]
fn other_threads_and_earlier_blocks_are_not_charged() {
    let before = block(512 * KIB);
    let ((), peak) = measure(|| {
        std::thread::scope(|s| {
            s.spawn(|| drop(block(1024 * KIB))).join().unwrap();
        });
        drop(block(64 * KIB));
    });
    // The thread's own handle and stack bookkeeping is allocated here.
    assert!((64 * KIB..128 * KIB).contains(&peak), "{peak}");
    drop(before);

    let old = block(64 * KIB);
    let ((), peak) = measure(|| {
        drop(old);
        drop(block(80 * KIB));
    });
    assert_eq!(peak, 16 * KIB);
}

// spec: none
// The module's documentation of nested calls; also after a panic inside.
#[test]
fn nested_calls_count_towards_the_outer_one() {
    let (inner, peak) = measure(|| {
        let _a = block(32 * KIB);
        let ((), inner) = measure(|| drop(block(64 * KIB)));
        inner
    });
    assert_eq!((inner, peak), (64 * KIB, 96 * KIB));

    let (kept, peak) = measure(|| {
        let (kept, _) = measure(|| block(64 * KIB));
        drop(block(16 * KIB));
        kept
    });
    assert_eq!(peak, 80 * KIB, "what the inner call left live still counts");
    drop(kept);

    let panicked = std::panic::catch_unwind(|| {
        measure(|| std::panic::resume_unwind(Box::new("expected")));
    });
    assert!(panicked.is_err());
    let ((), peak) = measure(|| drop(block(64 * KIB)));
    assert_eq!(peak, 64 * KIB, "a panic leaves the counters usable");
}

// spec: none
// The refusal is what keeps an attacker-sized request from swapping. Called
// on the allocator directly: through `Vec` it would abort the process.
#[test]
fn oversized_requests_are_refused_only_while_measuring() {
    use std::alloc::{GlobalAlloc, Layout};
    let over = Layout::from_size_align(HARD_CAP + 1, 8).unwrap();
    let small = Layout::from_size_align(64 * KIB, 8).unwrap();
    let ((), peak) = measure(|| {
        // SAFETY: the layouts have non-zero sizes; the only block obtained
        // is given back once, with the layout it was allocated with (the
        // refused `realloc` leaves it valid).
        unsafe {
            assert!(MeasuringAllocator.alloc(over).is_null());
            assert!(MeasuringAllocator.alloc_zeroed(over).is_null());
            let p = MeasuringAllocator.alloc(small);
            assert!(!p.is_null());
            assert!(MeasuringAllocator.realloc(p, small, HARD_CAP + 1).is_null());
            MeasuringAllocator.dealloc(p, small);
        }
    });
    assert_eq!(peak, 64 * KIB, "refused requests are not charged");
}
