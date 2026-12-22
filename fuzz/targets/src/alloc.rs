//! The bounded-allocation oracle.
//!
//! A target runs its body under [`measure`] (the measuring allocator of
//! `fsfast_testkit::alloc`, which keeps the peak of live bytes per thread)
//! and then checks the peak against a budget proportional to the input
//! length ([`check`]). Decoders that size a buffer from a length field
//! before validating it (the classic "attacker-sized allocation") fail this
//! check even when the allocation itself succeeds, and a single request
//! above `fsfast_testkit::alloc::HARD_CAP` aborts the process.
//!
//! The allocator has to be installed by the final binary (the fuzz targets
//! and the replay test) with
//! [`install_counting_allocator!`](crate::install_counting_allocator);
//! without it the counters stay at zero and the oracle passes vacuously.

pub use fsfast_testkit::alloc::{installed, measure};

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
