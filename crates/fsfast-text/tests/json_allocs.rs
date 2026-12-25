//! Allocations of reading a listing page, gated by the resource ledger
//! (`docs/resource-ledger.tsv`; CLAUDE.md, "Resource accounting").
//!
//! One test only: the counter is process wide.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use fsfast_testkit::ledger::{CountingAllocator, gate};
use fsfast_text::json;

mod common;

#[global_allocator]
static ALLOC: CountingAllocator = CountingAllocator::new();

fn count<T>(f: impl FnOnce() -> T) -> u64 {
    let before = ALLOC.allocations();
    let result = f();
    let after = ALLOC.allocations();
    drop(result);
    after - before
}

// spec: none
// Dependencies plan, section 8: the ledger row of step 2.5.
#[test]
fn a_listing_page_of_1000_objects() {
    let page = common::gcs_page(1_000);
    let ours = count(|| json::from_slice(page.as_bytes()).unwrap());
    let old = count(|| serde_json::from_slice::<serde_json::Value>(page.as_bytes()).unwrap());
    println!("ours {ours}, serde_json {old}");
    assert!(ours < old);
    gate("text.json.gcs_list_page.allocs", ours);
}
