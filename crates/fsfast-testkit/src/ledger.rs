//! The resource ledger gate (CLAUDE.md, "Resource accounting").
//!
//! `docs/resource-ledger.tsv` records what an operation costs in
//! *deterministic* counters: requests on the wire, bytes asked for,
//! allocations. A test measures the counter and calls [`gate`]; the test
//! fails when the value differs from the row. Growth therefore cannot land
//! unnoticed: the row has to change in the same commit, and the commit
//! says what grew and what the growth buys. A counter that got better
//! fails as well, so the ledger always states what the code does.
//!
//! Timings are not gated (they are noise on shared machines); they belong
//! in `docs/BENCHMARKS.md`.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicU64, Ordering};

/// The ledger, relative to this crate.
const LEDGER: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../docs/resource-ledger.tsv"
);

/// Compare `value` with the row `key` of `ledger` (the file's text).
///
/// Rows are `key <TAB> value <TAB> unit <TAB> what is measured`; blank lines
/// and lines starting with `#` are skipped.
pub fn check(ledger: &str, key: &str, value: u64) -> Result<(), String> {
    let mut found = None;
    for (i, line) in ledger.lines().enumerate() {
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split('\t').map(str::trim).collect();
        let [k, v, _unit, what] = fields.as_slice() else {
            return Err(format!(
                "resource ledger line {}: expected key, value, unit, description",
                i + 1
            ));
        };
        if what.is_empty() {
            return Err(format!("resource ledger line {}: no description", i + 1));
        }
        if *k == key {
            if found.is_some() {
                return Err(format!("resource ledger: {key} has two rows"));
            }
            found = Some(
                v.parse::<u64>()
                    .map_err(|_| format!("resource ledger line {}: {v} is not a number", i + 1))?,
            );
        }
    }
    match found {
        None => Err(format!(
            "resource ledger: no row for {key} (measured {value}); add one to docs/resource-ledger.tsv"
        )),
        Some(recorded) if value > recorded => Err(format!(
            "resource ledger: {key} grew from {recorded} to {value}. If the growth is intended, \
             change the row in the same commit and say in the commit what it buys"
        )),
        Some(recorded) if value < recorded => Err(format!(
            "resource ledger: {key} improved from {recorded} to {value}; lower the row to {value}"
        )),
        Some(_) => Ok(()),
    }
}

/// Fail the calling test unless `value` equals the ledger row `key`.
#[track_caller]
pub fn gate(key: &str, value: u64) {
    let ledger = match std::fs::read_to_string(LEDGER) {
        Ok(text) => text,
        Err(e) => panic!("{LEDGER}: {e}"),
    };
    if let Err(message) = check(&ledger, key, value) {
        panic!("{message}");
    }
}

/// An allocator that counts allocations, for gating allocation counts:
///
/// ```ignore
/// #[global_allocator]
/// static ALLOC: CountingAllocator = CountingAllocator::new();
/// let before = ALLOC.allocations();
/// // ... the code under measurement, on a current-thread runtime ...
/// gate("engine.x.allocations", ALLOC.allocations() - before);
/// ```
///
/// The count is process wide: keep such a test alone in its test binary.
#[derive(Debug, Default)]
pub struct CountingAllocator {
    allocations: AtomicU64,
}

impl CountingAllocator {
    /// A counter at zero.
    pub const fn new() -> Self {
        CountingAllocator {
            allocations: AtomicU64::new(0),
        }
    }

    /// Allocations and reallocations so far.
    pub fn allocations(&self) -> u64 {
        self.allocations.load(Ordering::Relaxed)
    }
}

// SAFETY: every method forwards its arguments unchanged to `System`, which
// upholds the `GlobalAlloc` contract; the only addition is an atomic counter
// increment, which neither allocates nor unwinds.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        self.allocations.fetch_add(1, Ordering::Relaxed);
        // SAFETY: the caller's obligations are passed on as they are.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` came from `System` through this allocator, with
        // this `layout`.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        self.allocations.fetch_add(1, Ordering::Relaxed);
        // SAFETY: as `alloc`.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        self.allocations.fetch_add(1, Ordering::Relaxed);
        // SAFETY: as `dealloc`; `new_size` is the caller's.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[cfg(test)]
mod tests {
    use super::check;

    const LEDGER: &str = "# key\tvalue\tunit\twhat\n\
        s3.read_range.small.requests\t1\trequests\tone GET\n\
        \n\
        s3.open_read.known.requests\t0\trequests\tno HEAD\n";

    #[test]
    fn equal_values_pass_and_any_difference_fails() {
        assert_eq!(check(LEDGER, "s3.read_range.small.requests", 1), Ok(()));
        assert_eq!(check(LEDGER, "s3.open_read.known.requests", 0), Ok(()));
        let grew = check(LEDGER, "s3.read_range.small.requests", 2).unwrap_err();
        assert!(grew.contains("grew from 1 to 2"), "{grew}");
        let better = check(LEDGER, "s3.read_range.small.requests", 0).unwrap_err();
        assert!(better.contains("lower the row to 0"), "{better}");
    }

    #[test]
    fn unknown_keys_and_malformed_ledgers_fail() {
        let missing = check(LEDGER, "gcs.read_range.small.requests", 1).unwrap_err();
        assert!(
            missing.contains("no row for gcs.read_range.small.requests"),
            "{missing}"
        );
        assert!(check("a.b\t1\trequests\n", "a.b", 1).is_err());
        assert!(check("a.b\tmany\trequests\tx\n", "a.b", 1).is_err());
        assert!(check("a.b\t1\trequests\t\n", "a.b", 1).is_err());
        assert!(check("a.b\t1\tn\tx\na.b\t1\tn\tx\n", "a.b", 1).is_err());
    }

    #[test]
    fn the_committed_ledger_is_wellformed() {
        let text = std::fs::read_to_string(super::LEDGER).unwrap();
        // A key that is not there reports "no row", anything else is a
        // format error.
        let e = check(&text, "no.such.key", 0).unwrap_err();
        assert!(e.contains("no row for no.such.key"), "{e}");
    }
}
