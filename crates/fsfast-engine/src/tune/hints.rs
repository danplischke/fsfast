//! Live hints (ADR-0004 section 2): the [`IoHints`] of one filesystem
//! instance as a shared, consistently readable value, and the per-handle
//! view that applies values fixed at open.
//!
//! Backends keep one [`TunedHints`] per instance and give each handle a
//! [`HintsView`]. Every operation takes **one** [`HintsView::snapshot`] at
//! its start and uses that copy throughout, so a later change (the tuner,
//! from A1a) never splits one operation between two hint sets. In A0b
//! nothing writes a [`TunedHints`]: every snapshot equals the value the
//! backend built at construction, which is what each backend and handle
//! used to copy.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use fsfast_core::IoHints;
use parking_lot::Mutex;

/// The live hints of one filesystem instance. One writer (the tuner, from
/// A1a), any number of readers.
///
/// A mutex rather than one atomic per field: readers need a consistent
/// tuple (a torn read could pair a new `coalesce_gap` with an old
/// `max_coalesced`, which neither plan would produce). The uncontended lock
/// costs tens of nanoseconds, taken once per operation against at least
/// tens of microseconds of I/O.
#[derive(Debug)]
pub struct TunedHints {
    cur: Mutex<IoHints>,
    generation: AtomicU64,
}

impl TunedHints {
    /// Live hints starting at `initial`, generation 0.
    pub fn new(initial: IoHints) -> Arc<Self> {
        Arc::new(TunedHints {
            cur: Mutex::new(initial),
            generation: AtomicU64::new(0),
        })
    }

    /// A consistent copy. Called once per operation, never per byte.
    pub fn snapshot(&self) -> IoHints {
        *self.cur.lock()
    }

    /// Bumped on every change (stats, tests).
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// Change the hints (the tuner only, from A1a; callers clamp to their
    /// bounds). Not used in A0b.
    #[allow(dead_code)] // the A1a tuner is the first writer
    pub(crate) fn set(&self, f: impl FnOnce(&mut IoHints)) {
        let mut g = self.cur.lock();
        f(&mut g);
        // Bumped under the lock, so a reader that sees the new generation
        // and then snapshots sees the new values.
        self.generation.fetch_add(1, Ordering::AcqRel);
    }
}

/// Per-handle values fixed at open, applied over the live hints (a
/// per-open `block_size` is an exact pin).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HintOverrides {
    /// Replaces [`IoHints::request_size`].
    pub request_size: Option<usize>,
    /// Replaces [`IoHints::max_concurrency`].
    pub max_concurrency: Option<usize>,
    /// Replaces [`IoHints::coalesce_gap`].
    pub coalesce_gap: Option<u64>,
    /// Replaces [`IoHints::max_coalesced`].
    pub max_coalesced: Option<u64>,
}

impl HintOverrides {
    /// `h` with these overrides applied.
    pub fn apply(&self, mut h: IoHints) -> IoHints {
        if let Some(v) = self.request_size {
            h.request_size = v;
        }
        if let Some(v) = self.max_concurrency {
            h.max_concurrency = v;
        }
        if let Some(v) = self.coalesce_gap {
            h.coalesce_gap = v;
        }
        if let Some(v) = self.max_coalesced {
            h.max_coalesced = v;
        }
        h
    }
}

/// A handle's view of its filesystem's live hints: what its `io_hints()`
/// returns.
#[derive(Debug, Clone)]
pub struct HintsView {
    base: Arc<TunedHints>,
    over: HintOverrides,
}

impl HintsView {
    /// A view of `base` with `over` applied.
    pub fn new(base: Arc<TunedHints>, over: HintOverrides) -> Self {
        HintsView { base, over }
    }

    /// `base.snapshot()` with the overrides applied. Take it once at the
    /// start of an operation.
    pub fn snapshot(&self) -> IoHints {
        self.over.apply(self.base.snapshot())
    }

    /// The overrides fixed at open.
    pub fn overrides(&self) -> HintOverrides {
        self.over
    }

    /// The filesystem's live hints this view reads.
    pub fn base(&self) -> &Arc<TunedHints> {
        &self.base
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(rs: usize) -> IoHints {
        IoHints {
            request_size: rs,
            max_concurrency: 7,
            coalesce_gap: 3,
            max_coalesced: 99,
        }
    }

    #[test]
    fn snapshot_is_the_initial_value_until_set() {
        let t = TunedHints::new(h(10));
        assert_eq!(t.snapshot(), h(10));
        assert_eq!(t.generation(), 0);
        let v = HintsView::new(t.clone(), HintOverrides::default());
        assert_eq!(v.snapshot(), h(10));
        t.set(|x| x.request_size = 20);
        assert_eq!(t.generation(), 1);
        assert_eq!(v.snapshot(), h(20));
    }

    #[test]
    fn overrides_replace_only_their_fields() {
        let t = TunedHints::new(h(10));
        let over = HintOverrides {
            request_size: Some(4096),
            ..HintOverrides::default()
        };
        let v = HintsView::new(t.clone(), over);
        assert_eq!(
            v.snapshot(),
            IoHints {
                request_size: 4096,
                ..h(10)
            }
        );
        // The live fields still move under an override; the pinned one not.
        t.set(|x| {
            x.request_size = 1;
            x.coalesce_gap = 5;
        });
        let s = v.snapshot();
        assert_eq!((s.request_size, s.coalesce_gap), (4096, 5));
        let all = HintOverrides {
            request_size: Some(1),
            max_concurrency: Some(2),
            coalesce_gap: Some(3),
            max_coalesced: Some(4),
        };
        assert_eq!(
            all.apply(IoHints::default()),
            IoHints {
                request_size: 1,
                max_concurrency: 2,
                coalesce_gap: 3,
                max_coalesced: 4,
            }
        );
    }
}
