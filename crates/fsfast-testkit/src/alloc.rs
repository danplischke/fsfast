//! Peak live bytes of the calling thread, for tests that bound memory.
//!
//! [`MeasuringAllocator`] wraps the system allocator and keeps, per thread,
//! the number of live bytes and the peak reached since the last [`measure`]
//! started. It answers "how much did this call hold at once", which a count
//! of allocations ([`crate::ledger::CountingAllocator`]) cannot: a decoder
//! that sizes one buffer from a length field before validating it makes a
//! single allocation.
//!
//! ```ignore
//! fsfast_testkit::install_measuring_allocator!();
//!
//! assert!(fsfast_testkit::alloc::installed());
//! let (result, peak) = measure(|| runtime.block_on(code_under_test()));
//! assert!(peak <= LIMIT);
//! ```
//!
//! What is counted:
//!
//! * Only threads that are inside [`measure`] are charged, so the test
//!   harness and other tests of the same binary are not. Work the measured
//!   call hands to another thread is not seen either: run async code on a
//!   current-thread runtime.
//! * A block allocated inside the call and freed on another thread stays
//!   charged; one allocated before the call (or elsewhere) and freed inside
//!   it lowers the live count, which can hide as many bytes. Create what the
//!   measurement is about inside the call.
//! * A `realloc` is charged for the old and the new block together until it
//!   returns, because the system allocator may have to copy. The peak is
//!   therefore an upper bound when a block grows in place.
//! * While measuring, a single allocation above [`HARD_CAP`] is refused (the
//!   allocator returns null and the process aborts with "memory allocation
//!   failed"), so a request for gigabytes is reported as a crash instead of
//!   pushing the machine into swap.
//!
//! The allocator has to be installed by the final binary with
//! [`install_measuring_allocator!`](crate::install_measuring_allocator);
//! without it every peak is 0 and a bound passes vacuously, so assert
//! [`installed`] first.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

/// A single allocation larger than this is refused while measuring.
pub const HARD_CAP: usize = 256 << 20;

thread_local! {
    // `const` initialisers and `Cell`s of plain values have no destructor
    // and never allocate, so they are safe to touch from inside the
    // allocator, also while a thread is being torn down.
    static ACTIVE: Cell<bool> = const { Cell::new(false) };
    static LIVE: Cell<isize> = const { Cell::new(0) };
    static PEAK: Cell<isize> = const { Cell::new(0) };
    static INSTALLED: Cell<bool> = const { Cell::new(false) };
}

/// The measuring global allocator (see the module docs).
#[derive(Debug, Default)]
pub struct MeasuringAllocator;

/// Charge `size` bytes; `false` refuses the allocation (nothing is charged).
fn on_alloc(size: usize) -> bool {
    if !ACTIVE.get() {
        return true;
    }
    if size > HARD_CAP {
        return false;
    }
    // Saturating: an allocator must not unwind, so not even an impossible
    // overflow may panic.
    let live = LIVE.get().saturating_add_unsigned(size);
    LIVE.set(live);
    PEAK.set(PEAK.get().max(live));
    true
}

fn on_dealloc(size: usize) {
    if ACTIVE.get() {
        LIVE.set(LIVE.get().saturating_sub_unsigned(size));
    }
}

// SAFETY: every block comes from `System` and goes back to `System`, with the
// pointer, layout and size the caller gave, so `System` upholds the contract.
// The additions are bookkeeping in thread-local `Cell`s, which neither
// allocates nor unwinds (constant initialisers, no destructors, saturating
// arithmetic), and returning null for a refused request, which is how a
// `GlobalAlloc` reports failure.
unsafe impl GlobalAlloc for MeasuringAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        INSTALLED.set(true);
        if !on_alloc(layout.size()) {
            return std::ptr::null_mut();
        }
        // SAFETY: the caller's obligations (a layout of non-zero size) are
        // passed on as they are.
        let p = unsafe { System.alloc(layout) };
        if p.is_null() {
            on_dealloc(layout.size());
        }
        p
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        INSTALLED.set(true);
        if !on_alloc(layout.size()) {
            return std::ptr::null_mut();
        }
        // SAFETY: as `alloc`.
        let p = unsafe { System.alloc_zeroed(layout) };
        if p.is_null() {
            on_dealloc(layout.size());
        }
        p
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        on_dealloc(layout.size());
        // SAFETY: the caller got `ptr` from this allocator with `layout`,
        // and every pointer this allocator returns came from `System` for
        // that layout.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if !on_alloc(new_size) {
            // Failure leaves the old block valid and charged.
            return std::ptr::null_mut();
        }
        // SAFETY: `ptr` and `layout` as in `dealloc`; the caller upholds
        // the conditions on `new_size`.
        let p = unsafe { System.realloc(ptr, layout, new_size) };
        // On success the old block is gone, on failure there is no new one.
        on_dealloc(if p.is_null() { new_size } else { layout.size() });
        p
    }
}

/// Install [`MeasuringAllocator`](crate::alloc::MeasuringAllocator) as the
/// global allocator of the binary.
#[macro_export]
macro_rules! install_measuring_allocator {
    () => {
        #[global_allocator]
        static FSFAST_MEASURING_ALLOCATOR: $crate::alloc::MeasuringAllocator =
            $crate::alloc::MeasuringAllocator;
    };
}

/// Whether the measuring allocator is the global allocator of this process.
pub fn installed() -> bool {
    // Make sure at least one allocation of this thread went through it.
    drop(std::hint::black_box(Box::new(0u8)));
    INSTALLED.get()
}

/// Run `f` and return its result together with the peak number of bytes of
/// this thread that were live at once during the call (not counting what was
/// live before it started). Calls may be nested: what the inner call held is
/// part of the outer one's peak.
pub fn measure<R>(f: impl FnOnce() -> R) -> (R, usize) {
    /// The outer measurement's state, put back also when `f` panics.
    struct Outer {
        active: bool,
        live: isize,
        peak: isize,
    }
    impl Drop for Outer {
        fn drop(&mut self) {
            let live = self.live.saturating_add(LIVE.get());
            let peak = self.live.saturating_add(PEAK.get());
            ACTIVE.set(self.active);
            LIVE.set(live);
            PEAK.set(self.peak.max(peak));
        }
    }
    let outer = Outer {
        active: ACTIVE.replace(true),
        live: LIVE.replace(0),
        peak: PEAK.replace(0),
    };
    let r = f();
    let peak = usize::try_from(PEAK.get()).unwrap_or(0);
    drop(outer);
    (r, peak)
}
