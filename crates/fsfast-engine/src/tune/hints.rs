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

/// The largest readahead maximum any writer can publish (128 MiB, PLAN
/// safety rule 2).
pub const READAHEAD_HARD_MAX: u64 = 128 << 20;

/// Engine-level knobs that are not part of [`IoHints`]: values the tuner
/// publishes for the readers of one filesystem instance.
///
/// Readers only load atomics, each on its own (a reader never needs two of
/// them to agree). Writers (the instance, one tuner per host) go through a
/// small mutex that derives the effective value.
#[derive(Debug, Default)]
pub struct LiveKnobs {
    /// Effective largest readahead window in bytes; 0 = unset (the
    /// reader's default). Derived from `base` and `tuned` on every write.
    readahead_max: AtomicU64,
    /// The largest value of the host tuners alone (0 = none): readers raise
    /// their own default to it but never go below it.
    tuned_max: AtomicU64,
    generation: AtomicU64,
    /// The wire request size of the instance's backend in bytes (0 =
    /// unknown): what a tuner sizes the readahead default from.
    request_size: AtomicU64,
    /// A user range on the readahead maximum (`autotune_bounds`), applied
    /// last; 0 = unset.
    bound_lo: AtomicU64,
    bound_hi: AtomicU64,
    writers: Mutex<Writers>,
}

/// The inputs of the effective readahead maximum.
#[derive(Debug, Default)]
struct Writers {
    /// The instance's own value (a user bound), or 0.
    base: u64,
    /// Next tuner writer id.
    next: u64,
    /// One value per host tuner that moved off its default. One instance
    /// talks to many hosts and all publish here, so the largest wins: no
    /// host's reader window is cut by another's smaller choice.
    tuned: std::collections::BTreeMap<u64, u64>,
}

impl Writers {
    fn effective(&self) -> u64 {
        self.tuned.values().copied().max().unwrap_or(self.base)
    }
}

impl LiveKnobs {
    /// Fresh knobs, everything unset, generation 0.
    pub fn new() -> Arc<Self> {
        Arc::new(LiveKnobs::default())
    }

    /// The tuned readahead maximum, `None` while unset.
    pub fn readahead_max(&self) -> Option<u64> {
        match self.readahead_max.load(Ordering::Acquire) {
            0 => None,
            v => Some(v),
        }
    }

    /// The largest readahead maximum a host tuner published, `None` while
    /// none has (an instance's own bound alone does not count).
    pub fn tuned_readahead_max(&self) -> Option<u64> {
        match self.tuned_max.load(Ordering::Acquire) {
            0 => None,
            v => Some(v),
        }
    }

    /// Bumped on every write that reaches [`LiveKnobs::readahead_max`]
    /// (stats, tests).
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// The backend's wire request size, if it told ([`Self::set_request_size`]).
    pub fn request_size(&self) -> Option<u64> {
        match self.request_size.load(Ordering::Acquire) {
            0 => None,
            v => Some(v),
        }
    }

    /// Tell the tuners the backend's effective request size in bytes (their
    /// readahead default is 8 requests). Call before the first request.
    pub fn set_request_size(&self, bytes: u64) {
        self.request_size.store(bytes, Ordering::Release);
    }

    /// Publish the instance's own readahead maximum (`None` or 0 clears
    /// it), e.g. from a user `autotune_bounds` entry. Values above
    /// [`READAHEAD_HARD_MAX`] are clamped to it, so no writer can exceed
    /// PLAN safety rule 2. A tuner's value, while it has one, wins.
    pub fn set_readahead_max(&self, v: Option<u64>) {
        let v = v.map_or(0, |v| v.min(READAHEAD_HARD_MAX));
        let mut w = self.writers.lock();
        w.base = v;
        self.publish(&w);
    }

    /// Set (`Some((lo, hi))`) or clear the user's range on the readahead
    /// maximum. It bounds every reader's window last, over a tuner's value
    /// and over a reader's own default alike (F-a1a-6). Clamped to
    /// `[1, READAHEAD_HARD_MAX]`; `lo` above `hi` is taken as `hi`.
    pub fn set_readahead_bounds(&self, b: Option<(u64, u64)>) {
        let (lo, hi) = b.map_or((0, 0), |(lo, hi)| {
            let hi = hi.clamp(1, READAHEAD_HARD_MAX);
            (lo.clamp(1, hi), hi)
        });
        // Each field is read on its own: storing `hi` first and `lo` last
        // can expose a mixed pair to a reader for one operation, which
        // `effective_readahead_max` keeps sane (it never lets lo pass hi).
        self.bound_hi.store(hi, Ordering::Release);
        self.bound_lo.store(lo, Ordering::Release);
        self.generation.fetch_add(1, Ordering::AcqRel);
    }

    /// The user's range on the readahead maximum, if any.
    pub fn readahead_bounds(&self) -> Option<(u64, u64)> {
        match (
            self.bound_lo.load(Ordering::Acquire),
            self.bound_hi.load(Ordering::Acquire),
        ) {
            (0, _) | (_, 0) => None,
            (lo, hi) => Some((lo.min(hi), hi)),
        }
    }

    /// The readahead maximum a reader whose own default is `default` uses
    /// for its next operation: a tuner's value only raises the reader's
    /// default (it was sized from the instance's request size; a reader
    /// opened with a larger block size keeps its own), the instance's value
    /// applies exactly, and the user's range bounds the result last.
    pub fn effective_readahead_max(&self, default: u64) -> u64 {
        let v = match self.tuned_readahead_max() {
            Some(t) => t.max(default),
            None => self.readahead_max().unwrap_or(default),
        };
        match self.readahead_bounds() {
            Some((lo, hi)) => v.clamp(lo, hi),
            None => v,
        }
    }

    /// A fresh id for a host tuner, for [`Self::set_tuned_readahead_max`].
    pub fn new_writer(&self) -> u64 {
        let mut w = self.writers.lock();
        w.next += 1;
        w.next
    }

    /// Publish (`Some`) or withdraw (`None`) the readahead maximum of host
    /// tuner `writer`. A tuner withdraws when it is back at the default, so
    /// the readers' own default applies instead of a value the tuner
    /// computed for a different request size. The effective value is the
    /// largest of the tuners' values, else the instance's own.
    pub fn set_tuned_readahead_max(&self, writer: u64, v: Option<u64>) {
        let mut w = self.writers.lock();
        match v.map(|v| v.clamp(1, READAHEAD_HARD_MAX)) {
            Some(v) => {
                w.tuned.insert(writer, v);
            }
            None => {
                w.tuned.remove(&writer);
            }
        }
        self.publish(&w);
    }

    fn publish(&self, w: &Writers) {
        self.tuned_max.store(
            w.tuned.values().copied().max().unwrap_or(0),
            Ordering::Release,
        );
        let new = w.effective();
        if self.readahead_max.swap(new, Ordering::AcqRel) != new {
            self.generation.fetch_add(1, Ordering::AcqRel);
        }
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
    fn live_knobs_unset_then_set_bumps_generation() {
        let l = LiveKnobs::new();
        assert_eq!(l.readahead_max(), None);
        assert_eq!(l.generation(), 0);
        l.set_readahead_max(Some(8 << 20));
        assert_eq!(l.readahead_max(), Some(8 << 20));
        assert_eq!(l.generation(), 1);
        l.set_readahead_max(None);
        assert_eq!(l.readahead_max(), None);
        assert_eq!(l.generation(), 2);
        // Zero is "unset" too.
        l.set_readahead_max(Some(0));
        assert_eq!(l.readahead_max(), None);
        // PLAN safety rule 2: never above the 128 MiB hard cap, whatever
        // the caller computed.
        l.set_readahead_max(Some(u64::MAX));
        assert_eq!(l.readahead_max(), Some(READAHEAD_HARD_MAX));
        assert_eq!(READAHEAD_HARD_MAX, 128 << 20);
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
