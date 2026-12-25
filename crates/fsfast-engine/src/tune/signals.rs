//! The signals `stats()` shows (ADR-0004 §7, PLAN §4.9 "Observability"):
//! key names, the counters behind the hidden signals, and the task-local
//! that tells demand reads from speculative ones.
//!
//! Every counter is a relaxed atomic; nothing here changes what is sent.
//! An absent `stats()` key means "not measured", never zero.

use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::tune::pins::{Knob, KnobSource};

/// `stats()` keys added by A0b, defined once for fsfast-py and the CLI.
pub mod keys {
    /// `ops[kind].bytes`: payload bytes of that kind.
    pub const OP_BYTES: &str = "bytes";
    /// `ops[kind].ttfb_p50_us`.
    pub const TTFB_P50_US: &str = "ttfb_p50_us";
    /// `ops[kind].ttfb_p99_us`.
    pub const TTFB_P99_US: &str = "ttfb_p99_us";
    /// `requests_by_class`: `{"get", "put", "free"}`.
    pub const REQUESTS_BY_CLASS: &str = "requests_by_class";
    /// `app_limited`: requests issued app-limited.
    pub const APP_LIMITED: &str = "app_limited";
    /// `size_buckets[op][bucket]`: `{"count", "ttfb_p50_us", "rate_p50_bps"}`.
    pub const SIZE_BUCKETS: &str = "size_buckets";
    /// `endpoints`: host limiters (`key`, `http_version`, `limit`,
    /// `in_flight`, `available`, `owner`).
    pub const ENDPOINTS: &str = "endpoints";
    /// `budget`: `capacity`, `in_use`, `available`, `overcommitted`,
    /// `peak_in_use`.
    pub const BUDGET: &str = "budget";
    /// `readahead`: see [`super::ReadaheadSnapshot`].
    pub const READAHEAD: &str = "readahead";
    /// `coalescing`: see [`super::CoalescingSnapshot`].
    pub const COALESCING: &str = "coalescing";
    /// `sftp`: see [`super::SftpSignals`].
    pub const SFTP: &str = "sftp";
    /// `smb`: see [`super::SmbSignals`].
    pub const SMB: &str = "smb";
    /// `tuner`: mode, objective, pins, knobs, per-open sources.
    pub const TUNER: &str = "tuner";
}

tokio::task_local! {
    /// Set (to `()`) while a task runs speculative work: readahead and
    /// block prefetches that no caller is waiting for. Task-local, so it is
    /// per task and deterministic under simulation. Not inherited by spawned
    /// tasks: engine code that spawns parts of a speculative fetch re-enters
    /// the scope for each (`parallel::run_parts`).
    static SPECULATIVE: ();
}

/// Run `fut` as speculative work: requests it issues are recorded with
/// `waiter = false` (app-limited). The engine wraps its prefetch tasks in
/// this; demand reads run outside it.
pub fn speculative<F: Future>(fut: F) -> impl Future<Output = F::Output> {
    SPECULATIVE.scope((), fut)
}

/// Whether the current task runs speculative work (see [`speculative`]).
/// False outside a tokio task.
pub fn is_speculative() -> bool {
    SPECULATIVE.try_with(|_| ()).is_ok()
}

/// Readahead counters, aggregated over the readers of one instance
/// (`stats()["readahead"]`).
#[derive(Debug, Default)]
pub struct ReadaheadStats {
    files: AtomicU64,
    hits: AtomicU64,
    misses: AtomicU64,
    resets: AtomicU64,
    window_bytes_max: AtomicU64,
    bytes_prefetched: AtomicU64,
    bytes_wasted: AtomicU64,
}

impl ReadaheadStats {
    /// A reader with readahead was created.
    pub fn add_file(&self) {
        self.files.fetch_add(1, Relaxed);
    }

    /// A read was served (at least starting) from prefetched data.
    pub fn add_hit(&self) {
        self.hits.fetch_add(1, Relaxed);
    }

    /// A read found nothing prefetched at its position.
    pub fn add_miss(&self) {
        self.misses.fetch_add(1, Relaxed);
    }

    /// A non-sequential read reset an open window to 0.
    pub fn add_reset(&self) {
        self.resets.fetch_add(1, Relaxed);
    }

    /// The window reached `w` bytes.
    pub fn note_window(&self, w: u64) {
        self.window_bytes_max.fetch_max(w, Relaxed);
    }

    /// `n` bytes were requested speculatively.
    pub fn add_prefetched(&self, n: u64) {
        self.bytes_prefetched.fetch_add(n, Relaxed);
    }

    /// `n` prefetched bytes were dropped unread.
    pub fn add_wasted(&self, n: u64) {
        self.bytes_wasted.fetch_add(n, Relaxed);
    }

    /// A point-in-time copy.
    pub fn snapshot(&self) -> ReadaheadSnapshot {
        ReadaheadSnapshot {
            files: self.files.load(Relaxed),
            hits: self.hits.load(Relaxed),
            misses: self.misses.load(Relaxed),
            resets: self.resets.load(Relaxed),
            window_bytes_max: self.window_bytes_max.load(Relaxed),
            bytes_prefetched: self.bytes_prefetched.load(Relaxed),
            bytes_wasted: self.bytes_wasted.load(Relaxed),
        }
    }

    /// Zero every counter.
    pub fn reset(&self) {
        for c in [
            &self.files,
            &self.hits,
            &self.misses,
            &self.resets,
            &self.window_bytes_max,
            &self.bytes_prefetched,
            &self.bytes_wasted,
        ] {
            c.store(0, Relaxed);
        }
    }
}

/// Copy of [`ReadaheadStats`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReadaheadSnapshot {
    /// Readers created with readahead.
    pub files: u64,
    /// Reads served from prefetched data.
    pub hits: u64,
    /// Reads that found nothing prefetched.
    pub misses: u64,
    /// Windows reset by a non-sequential read.
    pub resets: u64,
    /// Largest window reached, in bytes.
    pub window_bytes_max: u64,
    /// Bytes requested speculatively.
    pub bytes_prefetched: u64,
    /// Speculative bytes dropped unread (a lower bound: chunks dropped by
    /// closing the file are not counted).
    pub bytes_wasted: u64,
}

/// Range-coalescing counters of one instance (`stats()["coalescing"]`);
/// amplification is `bytes_fetched / bytes_requested`.
#[derive(Debug, Default)]
pub struct CoalescingStats {
    calls: AtomicU64,
    ranges: AtomicU64,
    groups: AtomicU64,
    bytes_requested: AtomicU64,
    bytes_fetched: AtomicU64,
}

impl CoalescingStats {
    /// One planned call: `ranges` requested ranges of `requested` bytes in
    /// total, fetched as `groups` requests of `fetched` bytes.
    pub fn record(&self, ranges: u64, groups: u64, requested: u64, fetched: u64) {
        self.calls.fetch_add(1, Relaxed);
        self.ranges.fetch_add(ranges, Relaxed);
        self.groups.fetch_add(groups, Relaxed);
        self.bytes_requested.fetch_add(requested, Relaxed);
        self.bytes_fetched.fetch_add(fetched, Relaxed);
    }

    /// Record a plan: `ranges` as requested, `groups` as fetched spans.
    pub fn record_plan(&self, ranges: &[std::ops::Range<u64>], groups: &[std::ops::Range<u64>]) {
        let requested = ranges.iter().map(|r| r.end.saturating_sub(r.start)).sum();
        let fetched = groups.iter().map(|r| r.end.saturating_sub(r.start)).sum();
        self.record(ranges.len() as u64, groups.len() as u64, requested, fetched);
    }

    /// A point-in-time copy.
    pub fn snapshot(&self) -> CoalescingSnapshot {
        CoalescingSnapshot {
            calls: self.calls.load(Relaxed),
            ranges: self.ranges.load(Relaxed),
            groups: self.groups.load(Relaxed),
            bytes_requested: self.bytes_requested.load(Relaxed),
            bytes_fetched: self.bytes_fetched.load(Relaxed),
        }
    }

    /// Zero every counter.
    pub fn reset(&self) {
        for c in [
            &self.calls,
            &self.ranges,
            &self.groups,
            &self.bytes_requested,
            &self.bytes_fetched,
        ] {
            c.store(0, Relaxed);
        }
    }
}

/// Copy of [`CoalescingStats`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CoalescingSnapshot {
    /// Planned calls.
    pub calls: u64,
    /// Ranges requested.
    pub ranges: u64,
    /// Requests issued for them.
    pub groups: u64,
    /// Bytes the caller asked for.
    pub bytes_requested: u64,
    /// Bytes fetched (requested plus bridged gaps).
    pub bytes_fetched: u64,
}

impl CoalescingSnapshot {
    /// `bytes_fetched / bytes_requested` (`None` before any call).
    pub fn amplification(&self) -> Option<f64> {
        (self.bytes_requested > 0)
            .then_some(self.bytes_fetched as f64 / self.bytes_requested as f64)
    }
}

/// The SFTP read window (`stats()["sftp"]`), over the instance's handles.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SftpSignals {
    /// Largest READ window reached by any handle (requests).
    pub window_max: u64,
    /// Window of the most recently finished pipelined read.
    pub window_last: u64,
    /// Configured maximum of requests in flight per handle.
    pub inflight_max: u64,
}

/// SMB credits (`stats()["smb"]`), summed over the instance's connections.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SmbSignals {
    /// Credits available to send with.
    pub credits_available: u64,
    /// Credits charged by requests in flight.
    pub credits_outstanding: u64,
    /// Times a request had to wait for credits.
    pub credit_waits: u64,
}

/// Per-open sources of one instance (`stats()["tuner"]["opens"]`): how
/// often each knob of a file open came from each source.
#[derive(Debug)]
pub struct OpenSources {
    counts: Box<[AtomicU64]>,
}

const SOURCES: [KnobSource; 5] = [
    KnobSource::Default,
    KnobSource::Profile,
    KnobSource::Online,
    KnobSource::UserPinned,
    KnobSource::UserCeiling,
];

impl Default for OpenSources {
    fn default() -> Self {
        OpenSources {
            counts: (0..Knob::ALL.len() * SOURCES.len())
                .map(|_| AtomicU64::new(0))
                .collect(),
        }
    }
}

impl OpenSources {
    fn index(knob: Knob, src: KnobSource) -> Option<usize> {
        let k = Knob::ALL.iter().position(|x| *x == knob)?;
        let s = SOURCES.iter().position(|x| *x == src)?;
        Some(k * SOURCES.len() + s)
    }

    /// Count one open whose `knob` came from `src`.
    pub fn add(&self, knob: Knob, src: KnobSource) {
        if let Some(i) = Self::index(knob, src) {
            self.counts[i].fetch_add(1, Relaxed);
        }
    }

    /// Non-zero counts, sorted by knob then source.
    pub fn snapshot(&self) -> Vec<(Knob, KnobSource, u64)> {
        let mut out = Vec::new();
        for knob in Knob::ALL {
            for src in SOURCES {
                if let Some(i) = Self::index(knob, src) {
                    let n = self.counts[i].load(Relaxed);
                    if n > 0 {
                        out.push((knob, src, n));
                    }
                }
            }
        }
        out
    }

    /// Zero every count.
    pub fn reset(&self) {
        for c in self.counts.iter() {
            c.store(0, Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn speculative_scope_is_per_task() {
        assert!(!is_speculative());
        speculative(async {
            assert!(is_speculative());
            // A task spawned from speculative work does not inherit it.
            let inner = tokio::spawn(async { is_speculative() }).await.unwrap();
            assert!(!inner);
        })
        .await;
        assert!(!is_speculative());
    }

    /// Sequential reads hit the prefetch pipeline, a random seek resets
    /// the window, and the reads issued are exactly those of a reader
    /// without counters (observation only).
    #[tokio::test(start_paused = true)]
    async fn reader_counts_readahead_without_changing_requests() {
        use std::sync::Arc;

        use fsfast_core::{IoHints, ReadHandle};

        use crate::testing::{MemReadHandle, pattern};
        use crate::{CacheMode, FileReader, MemoryBudget, ReaderConfig};

        async fn run(stats: Option<Arc<ReadaheadStats>>) -> Vec<std::ops::Range<u64>> {
            let m = Arc::new(MemReadHandle::new(pattern(64_000)).with_hints(IoHints {
                request_size: 1000,
                max_concurrency: 4,
                ..IoHints::default()
            }));
            let h: Arc<dyn ReadHandle> = m.clone();
            let mut r = FileReader::new(
                h,
                ReaderConfig {
                    cache: CacheMode::Readahead,
                    min_readahead: 100,
                    max_readahead: Some(8000),
                    budget: Some(MemoryBudget::unlimited()),
                    ..ReaderConfig::default()
                },
            );
            if let Some(s) = stats {
                r.set_readahead_stats(s);
            }
            let mut buf = vec![0u8; 500];
            for _ in 0..20 {
                r.read_into(&mut buf).await.unwrap();
            }
            r.seek(std::io::SeekFrom::Start(50_000)).unwrap();
            r.read_into(&mut buf).await.unwrap();
            r.close().await.unwrap();
            let mut req = m.requested();
            req.sort_by_key(|x| (x.start, x.end));
            req
        }

        let st = Arc::new(ReadaheadStats::default());
        let with = run(Some(st.clone())).await;
        let without = run(None).await;
        assert_eq!(with, without, "counters must not change the requests");
        let s = st.snapshot();
        assert_eq!(s.files, 1);
        assert!(s.hits > 0, "{s:?}");
        assert!(s.misses >= 2, "first read and the seek: {s:?}");
        assert_eq!(s.resets, 1, "{s:?}");
        assert_eq!(s.window_bytes_max, 8000);
        assert!(s.bytes_prefetched > 0, "{s:?}");
        assert!(
            s.bytes_wasted > 0,
            "the seek dropped prefetched chunks: {s:?}"
        );
    }

    /// A [`fsfast_core::ReadHandle`] that records `(range,
    /// is_speculative())` for every `read_at`.
    mod spy {
        use std::ops::Range;
        use std::sync::Arc;

        use async_trait::async_trait;
        use bytes::Bytes;
        use fsfast_core::{FileInfo, IoHints, ReadHandle, Result};
        use parking_lot::Mutex;

        use super::is_speculative;
        use crate::testing::{MemReadHandle, pattern};

        #[derive(Debug)]
        pub(super) struct Spy {
            inner: MemReadHandle,
            seen: Mutex<Vec<(Range<u64>, bool)>>,
        }

        impl Spy {
            /// A `size`-byte file served in `request_size` requests.
            pub(super) fn new(size: usize, request_size: usize) -> Arc<Spy> {
                Arc::new(Spy {
                    inner: MemReadHandle::new(pattern(size)).with_hints(IoHints {
                        request_size,
                        max_concurrency: 4,
                        ..IoHints::default()
                    }),
                    seen: Mutex::new(Vec::new()),
                })
            }

            pub(super) fn seen(&self) -> Vec<(Range<u64>, bool)> {
                self.seen.lock().clone()
            }
        }

        #[async_trait]
        impl ReadHandle for Spy {
            fn info(&self) -> &FileInfo {
                self.inner.info()
            }
            fn io_hints(&self) -> IoHints {
                self.inner.io_hints()
            }
            async fn read_at(&self, offset: u64, len: usize) -> Result<Bytes> {
                self.seen
                    .lock()
                    .push((offset..offset + len as u64, is_speculative()));
                self.inner.read_at(offset, len).await
            }
        }
    }

    /// The readahead's prefetches run in the speculative scope (their HTTP
    /// requests are recorded with `waiter = false`); the reads a caller
    /// awaits do not.
    #[tokio::test(start_paused = true)]
    async fn readahead_prefetches_are_speculative_and_demand_reads_are_not() {
        use std::sync::Arc;

        use fsfast_core::ReadHandle;

        use crate::{CacheMode, FileReader, MemoryBudget, ReaderConfig};

        let spy = spy::Spy::new(64_000, 1000);
        let h: Arc<dyn ReadHandle> = spy.clone();
        let mut r = FileReader::new(
            h,
            ReaderConfig {
                cache: CacheMode::Readahead,
                min_readahead: 100,
                max_readahead: Some(8000),
                budget: Some(MemoryBudget::unlimited()),
                ..ReaderConfig::default()
            },
        );
        let mut buf = vec![0u8; 500];
        for _ in 0..20 {
            r.read_into(&mut buf).await.unwrap();
        }
        r.close().await.unwrap();
        let seen = spy.seen();
        let first = seen
            .iter()
            .find(|(rg, _)| rg.start == 0)
            .expect("first read");
        assert!(
            !first.1,
            "the first read is awaited by the caller: {seen:?}"
        );
        assert!(
            seen.iter().any(|(_, spec)| *spec),
            "sequential reads prefetch speculatively: {seen:?}"
        );
    }

    /// Run a block-cache reader (`background` cache: prefetch on) over a
    /// spy and return every request it made: one small read at offset 0,
    /// then a read of block 1 (which waits for the prefetch). Blocks are
    /// `block_size` bytes, requests `request_size`.
    async fn block_prefetch_requests(
        block_size: usize,
        request_size: usize,
    ) -> Vec<(std::ops::Range<u64>, bool)> {
        use std::sync::Arc;

        use fsfast_core::ReadHandle;

        use crate::{BlockCacheConfig, CacheMode, FileReader, MemoryBudget, ReaderConfig};

        let spy = spy::Spy::new(block_size * 8, request_size);
        let h: Arc<dyn ReadHandle> = spy.clone();
        let mut r = FileReader::new(
            h,
            ReaderConfig {
                cache: CacheMode::Blocks(BlockCacheConfig {
                    block_size: Some(block_size),
                    max_blocks: 4,
                    prefetch: true,
                }),
                budget: Some(MemoryBudget::unlimited()),
                ..ReaderConfig::default()
            },
        );
        let mut buf = vec![0u8; 100];
        r.read_into(&mut buf).await.unwrap();
        // Served from the prefetched block: no demand request for block 1.
        r.seek(std::io::SeekFrom::Start(block_size as u64 + 10))
            .unwrap();
        r.read_into(&mut buf).await.unwrap();
        // Let block 2's prefetch (started by the second read) issue.
        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        r.close().await.unwrap();
        spy.seen()
    }

    /// Exact app-limited counts for the block cache (ADR-0004 A0b note 1):
    /// the demand fetch of block 0 is not speculative; every request of the
    /// prefetched blocks 1 and 2 is, and block 1 needs no demand request.
    fn assert_block_prefetch_split(seen: &[(std::ops::Range<u64>, bool)], block: u64) {
        assert!(!seen.is_empty());
        for (rg, spec) in seen {
            let idx = rg.start / block;
            assert_eq!(
                (rg.end - 1) / block,
                idx,
                "requests stay within one block: {seen:?}"
            );
            assert_eq!(
                *spec,
                idx >= 1,
                "block {idx}: demand iff block 0, request {rg:?}: {seen:?}"
            );
        }
        for idx in 0..=2 {
            let covered: u64 = seen
                .iter()
                .filter(|(rg, _)| rg.start / block == idx)
                .map(|(rg, _)| rg.end - rg.start)
                .sum();
            assert_eq!(covered, block, "block {idx} fetched once: {seen:?}");
        }
    }

    /// Small blocks: one request per block.
    #[tokio::test(start_paused = true)]
    async fn block_cache_prefetch_is_speculative() {
        let seen = block_prefetch_requests(1000, 1000).await;
        assert_block_prefetch_split(&seen, 1000);
    }

    /// Large blocks (fsspec `block_size=50 MiB` style): a block is fetched as
    /// parallel parts, each its own task; the parts of a prefetched block
    /// still count as speculative.
    #[tokio::test(start_paused = true)]
    async fn large_block_prefetch_parts_are_speculative() {
        let seen = block_prefetch_requests(4000, 1000).await;
        assert!(
            seen.iter().filter(|(rg, _)| rg.start < 4000).count() > 1,
            "block 0 was fetched in parts: {seen:?}"
        );
        assert_block_prefetch_split(&seen, 4000);
    }

    #[test]
    fn coalescing_amplification() {
        let c = CoalescingStats::default();
        assert_eq!(c.snapshot().amplification(), None);
        let groups = [0..30, 30..30];
        c.record_plan(&[0..10, 20..30], &groups[..1]);
        let s = c.snapshot();
        assert_eq!((s.calls, s.ranges, s.groups), (1, 2, 1));
        assert_eq!(s.amplification(), Some(1.5));
        c.reset();
        assert_eq!(c.snapshot(), CoalescingSnapshot::default());
    }

    #[test]
    fn readahead_counters() {
        let r = ReadaheadStats::default();
        r.add_file();
        r.add_hit();
        r.add_miss();
        r.add_reset();
        r.note_window(10);
        r.note_window(4);
        r.add_prefetched(7);
        r.add_wasted(3);
        let s = r.snapshot();
        assert_eq!(s.window_bytes_max, 10);
        assert_eq!((s.files, s.hits, s.misses, s.resets), (1, 1, 1, 1));
        assert_eq!((s.bytes_prefetched, s.bytes_wasted), (7, 3));
        r.reset();
        assert_eq!(r.snapshot(), ReadaheadSnapshot::default());
    }

    #[test]
    fn open_sources() {
        let o = OpenSources::default();
        o.add(Knob::RequestSize, KnobSource::Default);
        o.add(Knob::RequestSize, KnobSource::Default);
        o.add(Knob::CacheStrategy, KnobSource::UserPinned);
        assert_eq!(
            o.snapshot(),
            vec![
                (Knob::RequestSize, KnobSource::Default, 2),
                (Knob::CacheStrategy, KnobSource::UserPinned, 1),
            ]
        );
        o.reset();
        assert!(o.snapshot().is_empty());
    }
}
