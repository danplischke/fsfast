//! What a disabled event allocates, gated by the resource ledger
//! (`docs/resource-ledger.tsv`; CLAUDE.md, "Resource accounting").
//!
//! One test only: the counter is process wide.

use std::hint::black_box;

use fsfast_core::log::{self, Event, Level, Sink};
use fsfast_testkit::ledger::{CountingAllocator, gate};

#[global_allocator]
static ALLOC: CountingAllocator = CountingAllocator::new();

struct Warnings;

impl Sink for Warnings {
    fn max_level(&self) -> Option<Level> {
        Some(Level::WARN)
    }
    fn event(&self, event: &Event<'_>) {
        black_box(event.fields().count());
    }
}

/// Allocations of 1,000 runs of `body`.
fn count(body: impl Fn()) -> u64 {
    body();
    let before = ALLOC.allocations();
    for _ in 0..1000 {
        body();
    }
    ALLOC.allocations() - before
}

// spec: none
// The plan, section 8: `core.log.disabled.allocs`, recorded with `tracing`
// first and then held by ours. The arguments would allocate if evaluated.
#[test]
fn a_disabled_event_allocates_nothing() {
    macro_rules! event {
        ($log:ident) => {
            $log::debug!(
                path = String::from("a/b"),
                n = 1,
                "message {}",
                "x".repeat(3)
            )
        };
    }
    let old = tracing_subscriber::fmt()
        .with_env_filter("warn")
        .with_writer(std::io::sink)
        .finish();
    let old = tracing::subscriber::with_default(old, || count(|| event!(tracing)));
    assert_eq!(old, 0, "the row was recorded with tracing");

    assert_eq!(count(|| event!(log)), 0, "without a sink");
    log::set_global_default(Warnings).unwrap();
    gate("core.log.disabled.allocs", count(|| event!(log)));
    // The counter does count, and so does the event when it is wanted.
    assert_ne!(count(|| log::warn!(path = String::from("a/b"))), 0);
}
