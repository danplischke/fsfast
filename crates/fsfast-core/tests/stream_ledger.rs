//! Allocation counts of `buffered`, gated by the resource ledger
//! (`docs/resource-ledger.tsv`; CLAUDE.md, "Resource accounting").
//!
//! One test only: the counter is process wide, and a second test running
//! on another thread would be counted as well.

use std::future::ready;

use fsfast_core::stream::{StreamExt, block_on, iter};
use fsfast_testkit::ledger::{CountingAllocator, gate};

#[global_allocator]
static ALLOC: CountingAllocator = CountingAllocator::new();

/// What std's `Mutex` allocates by itself: on macOS it puts a `pthread` mutex
/// into a box when it is first locked; on Linux and Windows it is a futex and
/// allocates nothing. Each stream here has one lock, that of its queue, and the
/// ledger's rows are without it.
const LOCK: u64 = if cfg!(target_os = "macos") { 1 } else { 0 };

/// The allocations of `run`, which returns the sum of 0 to 15.
fn count(run: impl Fn() -> u32) -> u64 {
    assert_eq!(run(), 120);
    let before = ALLOC.allocations();
    let sum = run();
    let allocations = ALLOC.allocations() - before;
    assert_eq!(sum, 120);
    allocations
}

// spec: none
// docs/phases/dependencies-plan.md, section 8: 16 ready futures through
// `buffered`. Summed and not collected, so that only the stream's own
// allocations count.
#[test]
fn sixteen_ready_futures_through_buffered() {
    let ours = count(|| {
        let mut s = iter((0..16u32).map(ready)).buffered(16);
        let mut sum = 0;
        while let Some(n) = s.next().now() {
            sum += n;
        }
        sum
    });
    let theirs = count(|| {
        let s = futures::stream::iter((0..16u32).map(ready));
        let mut s = futures::StreamExt::buffered(s, 16);
        let mut sum = 0;
        while let Some(n) = futures::StreamExt::next(&mut s).now() {
            sum += n;
        }
        sum
    });
    println!("16 ready futures: ours {ours}, the futures crate {theirs}");
    gate("core.buffered.16.allocs", ours - LOCK);
    assert!(ours <= theirs);

    // Futures that wait once and so need a waker each. `block_on` allocates
    // one for itself in both.
    let waits = |i| async move {
        tokio::task::yield_now().await;
        i
    };
    // 16 at a time: twice the same numbers, and 60 times.
    let ours = |rounds: u32| {
        count(|| {
            let items = (0..rounds * 16).map(|i| waits(i % 16));
            let mut s = std::pin::pin!(iter(items).buffered(16));
            block_on(async {
                let mut sum = 0;
                while let Some(n) = s.next().await {
                    sum += n;
                }
                sum / rounds
            })
        })
    };
    let theirs = |rounds: u32| {
        count(|| {
            let items = futures::stream::iter((0..rounds * 16).map(|i| waits(i % 16)));
            let mut s = std::pin::pin!(futures::StreamExt::buffered(items, 16));
            block_on(async {
                let mut sum = 0;
                while let Some(n) = futures::StreamExt::next(&mut s).await {
                    sum += n;
                }
                sum / rounds
            })
        })
    };
    for rounds in [1, 60] {
        let (ours, theirs) = (ours(rounds), theirs(rounds));
        let n = rounds * 16;
        println!("{n} waiting futures: ours {ours}, the futures crate {theirs}");
    }
    gate("core.buffered.960x16.waiting.allocs", ours(60) - LOCK);
}

/// Poll once: everything here is ready.
trait Now: Future + Sized {
    fn now(self) -> Self::Output {
        fsfast_core::stream::FutureExt::now_or_never(self).expect("ready")
    }
}
impl<F: Future> Now for F {}
