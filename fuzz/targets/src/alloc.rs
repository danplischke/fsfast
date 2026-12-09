//! The bounded-allocation oracle.
//!
//! [`CountingAlloc`] wraps the system allocator and keeps, per thread, the
//! number of live bytes and the peak reached since the last [`measure`]
//! started. A target runs its body under [`measure`] and then checks the
//! peak against a budget proportional to the input length ([`check`]).
//! Decoders that size a buffer from a length field before validating it
//! (the classic "attacker-sized allocation") fail this check even when the
//! allocation itself succeeds.
//!
//! The counters only move on threads that are inside [`measure`], so the
//! libtest harness and libFuzzer's own allocations are not charged. While
//! measuring, a single allocation above [`HARD_CAP`] is refused (the
//! allocation returns null and the process aborts with "memory allocation
//! failed"), so a decoder asking for gigabytes is reported as a crash
//! instead of pushing the machine into swap.
//!
//! The allocator has to be installed by the final binary (the fuzz targets
//! and the replay test) with [`install_counting_allocator!`]; without it
//! the counters stay at zero and the oracle passes vacuously.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

/// A single allocation larger than this is refused while measuring.
pub const HARD_CAP: usize = 256 << 20;

thread_local! {
    // `const` initialisers and `Cell<usize>`/`Cell<bool>` have no
    // destructor and never allocate, so they are safe to touch from inside
    // the allocator.
    static ACTIVE: Cell<bool> = const { Cell::new(false) };
    static LIVE: Cell<isize> = const { Cell::new(0) };
    static PEAK: Cell<isize> = const { Cell::new(0) };
    static INSTALLED: Cell<bool> = const { Cell::new(false) };
}

/// The counting global allocator (see the module docs).
pub struct CountingAlloc;

fn on_alloc(size: usize) -> bool {
    ACTIVE.with(|a| {
        if !a.get() {
            return true;
        }
        if size > HARD_CAP {
            return false;
        }
        let live = LIVE.with(|l| {
            let v = l.get() + size as isize;
            l.set(v);
            v
        });
        PEAK.with(|p| p.set(p.get().max(live)));
        true
    })
}

fn on_dealloc(size: usize) {
    ACTIVE.with(|a| {
        if a.get() {
            LIVE.with(|l| l.set(l.get() - size as isize));
        }
    });
}

// SAFETY: every method forwards to `System` with the caller's layout and
// pointer unchanged; the bookkeeping only touches thread-local `Cell`s that
// neither allocate nor have destructors. Returning null for an oversized
// request is the documented way for a `GlobalAlloc` to report failure.
unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        INSTALLED.with(|i| i.set(true));
        if !on_alloc(layout.size()) {
            return std::ptr::null_mut();
        }
        // SAFETY: forwarded unchanged; the caller upholds `alloc`'s contract.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        INSTALLED.with(|i| i.set(true));
        if !on_alloc(layout.size()) {
            return std::ptr::null_mut();
        }
        // SAFETY: forwarded unchanged; the caller upholds the contract.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        on_dealloc(layout.size());
        // SAFETY: `ptr` was returned by `System` for this layout.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if !on_alloc(new_size) {
            return std::ptr::null_mut();
        }
        // SAFETY: `ptr`/`layout` come from `System`; the caller upholds the
        // rest of `realloc`'s contract.
        let p = unsafe { System.realloc(ptr, layout, new_size) };
        if p.is_null() {
            on_dealloc(new_size);
        } else {
            on_dealloc(layout.size());
        }
        p
    }
}

/// Install [`CountingAlloc`] as the global allocator of the binary.
#[macro_export]
macro_rules! install_counting_allocator {
    () => {
        #[global_allocator]
        static FSFAST_FUZZ_ALLOC: $crate::alloc::CountingAlloc = $crate::alloc::CountingAlloc;
    };
}

/// Whether the counting allocator is the global allocator of this process.
pub fn installed() -> bool {
    // Make sure at least one allocation went through the allocator.
    drop(std::hint::black_box(Box::new(0u8)));
    INSTALLED.with(Cell::get)
}

/// Run `f` and return its result together with the peak number of bytes
/// that were live at once during the call (not counting what was live
/// before it started).
pub fn measure<R>(f: impl FnOnce() -> R) -> (R, usize) {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            ACTIVE.with(|a| a.set(self.0));
        }
    }
    let was = ACTIVE.with(|a| a.replace(true));
    let saved_live = LIVE.with(|l| l.replace(0));
    let saved_peak = PEAK.with(|p| p.replace(0));
    let reset = Reset(was);
    let r = f();
    drop(reset);
    let peak = PEAK.with(|p| p.replace(saved_peak)).max(0) as usize;
    LIVE.with(|l| l.set(saved_live));
    (r, peak)
}

/// Allocation budget of a target: `per_byte` bytes per input byte plus a
/// fixed `base` (crypto key schedules, lazily compiled regexes, error
/// strings).
#[derive(Debug, Clone, Copy)]
pub struct Budget {
    /// Fixed allowance.
    pub base: usize,
    /// Allowance per input byte.
    pub per_byte: usize,
}

impl Budget {
    /// The default: 1 MiB plus 128 bytes per input byte. Generous enough
    /// for tree-building parsers (an XML element or JSON value costs tens
    /// of bytes for a handful of input bytes), far below what a length
    /// field read from the input can request.
    pub const DEFAULT: Budget = Budget {
        base: 1 << 20,
        per_byte: 128,
    };

    /// The limit for an input of `len` bytes plus `extra` legitimately
    /// produced bytes (e.g. a successful decompression's output).
    pub fn limit(self, len: usize, extra: usize) -> usize {
        self.base
            .saturating_add(len.saturating_mul(self.per_byte))
            .saturating_add(extra.saturating_mul(2))
    }
}

/// Run `body` under the allocation oracle. `body` returns the number of
/// bytes it legitimately produced beyond the input (0 for most decoders).
///
/// The first over-budget run is repeated once, so one-time lazy
/// initialisation (a `LazyLock` regex, a thread-local cache) is not
/// reported; a second over-budget run panics with the numbers.
pub fn check(name: &str, len: usize, budget: Budget, mut body: impl FnMut() -> usize) {
    let (extra, peak) = measure(&mut body);
    let limit = budget.limit(len, extra);
    if peak <= limit {
        return;
    }
    let (extra, peak) = measure(&mut body);
    let limit = budget.limit(len, extra);
    assert!(
        peak <= limit,
        "{name}: bounded-allocation oracle: peak {peak} live bytes for a {len}-byte input \
         (budget {limit} = {} + {} * {len} + 2 * {extra} produced)",
        budget.base,
        budget.per_byte,
    );
}
