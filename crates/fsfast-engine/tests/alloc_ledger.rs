//! Allocation counts of the engine's hot paths, gated by the resource
//! ledger (`docs/resource-ledger.tsv`; CLAUDE.md, "Resource accounting").
//!
//! One test only: the counter is process wide, and a second test running
//! on another thread would be counted as well.

use std::sync::Arc;

use bytes::Bytes;
use fsfast_core::{FileInfo, ReadHandle, Result, async_trait};
use fsfast_engine::parallel::read_parallel_into;
use fsfast_testkit::ledger::{CountingAllocator, gate};

#[global_allocator]
static ALLOC: CountingAllocator = CountingAllocator::new();

/// A handle that writes straight into the caller's memory and allocates
/// nothing itself, so every allocation counted is the engine's.
#[derive(Debug)]
struct Native {
    info: FileInfo,
}

#[async_trait]
impl ReadHandle for Native {
    fn info(&self) -> &FileInfo {
        &self.info
    }

    async fn read_at(&self, offset: u64, len: usize) -> Result<Bytes> {
        let end = (offset + len as u64).min(self.info.size);
        Ok((offset..end).map(|i| i as u8).collect::<Vec<u8>>().into())
    }

    fn fills_caller_buffers(&self) -> bool {
        true
    }

    async fn read_at_into(&self, offset: u64, dst: &mut [u8]) -> Result<usize> {
        let n = (self.info.size.saturating_sub(offset) as usize).min(dst.len());
        for (i, b) in dst[..n].iter_mut().enumerate() {
            *b = (offset + i as u64) as u8;
        }
        // One suspension, as a request would have.
        tokio::task::yield_now().await;
        Ok(n)
    }
}

#[test]
fn parallel_reads_into_caller_memory() {
    const PART: usize = 1 << 20;
    const PARTS: usize = 8;
    let handle: Arc<dyn ReadHandle> = Arc::new(Native {
        info: FileInfo::file("f", (PART * PARTS) as u64),
    });
    let mut dst = vec![0u8; PART * PARTS];
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let read = |dst: &mut [u8]| {
        rt.block_on(read_parallel_into(&handle, 0, dst, PART, 4, None))
            .unwrap()
    };
    // Once before measuring: lazily initialised state is not the cost of a
    // read.
    assert_eq!(read(&mut dst), PART * PARTS);
    let before = ALLOC.allocations();
    assert_eq!(read(&mut dst), PART * PARTS);
    let allocations = ALLOC.allocations() - before;
    assert!(dst.iter().enumerate().all(|(i, b)| *b == i as u8));
    gate(
        "engine.read_parallel_into.native_8x1mib.allocations",
        allocations,
    );
}
