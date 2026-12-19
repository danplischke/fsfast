//! Adaptive sequential readahead (Linux-style window growth).
//!
//! State: a deque of contiguous [`Fetch`] chunks `[front.start, back.end)`
//! that starts at (or before) the next expected read position, the current
//! window size (0 = random mode, no prefetch) and the end of the previous
//! read for sequential detection.

use std::collections::VecDeque;
use std::sync::Arc;

use bytes::Bytes;
use fsfast_core::Result;
use tokio::time::Instant;

use super::jumps::JumpAhead;
use super::{Ctx, Fetch};
use crate::sm::readahead::{RaWindow, WindowSet, plan_chunk};
use crate::tune::signals::ReadaheadStats;

pub(super) struct Readahead {
    chunks: VecDeque<Fetch>,
    /// Window size, end of the previous read and bytes consumed since the
    /// window grew (`sm/readahead.rs`).
    win: RaWindow,
    /// Requests ahead of reads that jump.
    jumps: JumpAhead,
    /// Counters for `stats()["readahead"]` (observation only).
    stats: Option<Arc<ReadaheadStats>>,
}

impl Readahead {
    pub(super) fn new(min_window: u64, max_window: u64) -> Self {
        Readahead {
            chunks: VecDeque::new(),
            win: RaWindow::new(min_window, max_window),
            jumps: JumpAhead::default(),
            stats: None,
        }
    }

    /// Change the window maximum (a live tuned value, snapshotted once per
    /// operation by the reader).
    pub(super) fn set_max_window(&mut self, max_window: u64) {
        self.win.set_max_window(max_window);
    }

    pub(super) fn set_stats(&mut self, stats: Arc<ReadaheadStats>) {
        self.stats = Some(stats);
    }

    pub(super) fn clear(&mut self) {
        self.chunks.clear();
        self.jumps.clear(self.stats.as_deref());
    }

    /// Drop every chunk; the bytes beyond `consumed` (the end of the last
    /// read) that nobody read are counted as wasted.
    fn drop_chunks(&mut self) {
        if let Some(st) = &self.stats {
            let from = self.win.last_end().unwrap_or(0);
            let wasted: u64 = self
                .chunks
                .iter()
                .map(|c| c.end.saturating_sub(c.start.max(from)))
                .sum();
            if wasted > 0 {
                st.add_wasted(wasted);
            }
        }
        self.chunks.clear();
    }

    /// Count a window change the state machine made (a set to the same
    /// value counts too).
    fn note_set(&self, set: Option<WindowSet>) {
        if let (Some(st), Some(s)) = (&self.stats, set) {
            if s.to == 0 && s.from != 0 {
                st.add_reset();
            }
            st.note_window(s.to);
        }
    }

    fn covers(&self, pos: u64) -> bool {
        match (self.chunks.front(), self.chunks.back()) {
            (Some(f), Some(b)) => f.start <= pos && pos < b.end,
            _ => false,
        }
    }

    /// A seek away from the prefetched range cancels the prefetches now, so
    /// their bandwidth is freed even if no read follows.
    pub(super) fn on_seek(&mut self, pos: u64) {
        if !self.covers(pos) && self.win.last_end() != Some(pos) && !self.chunks.is_empty() {
            tracing::trace!(pos, "readahead: seek away, cancelling prefetch");
            self.drop_chunks();
        }
    }

    /// Classify the read at `pos` and drop/cancel what it makes useless.
    fn observe(&mut self, pos: u64, n: usize) {
        if self.covers(pos) {
            if let Some(st) = &self.stats {
                st.add_hit();
            }
            while self.chunks.front().is_some_and(|c| c.end <= pos) {
                self.chunks.pop_front();
            }
            let set = self.win.on_hit(n);
            self.note_set(set);
            return;
        }
        if let Some(st) = &self.stats {
            st.add_miss();
        }
        self.miss(pos, n);
    }

    /// The read at `pos` is not in the chunks.
    fn miss(&mut self, pos: u64, n: usize) {
        self.drop_chunks();
        let set = self.win.on_miss(pos, n);
        self.note_set(set);
        if let Some(s) = set
            && s.to != 0
        {
            tracing::trace!(pos, window = s.to, "readahead: sequential access detected");
        }
    }

    /// The data of a read that jumps to `pos`, if it was fetched ahead.
    async fn jump(&mut self, ctx: &Ctx, pos: u64, n: usize) -> Option<Bytes> {
        let sequential = self.covers(pos) || self.win.last_end() == Some(pos);
        if sequential || !JumpAhead::applies(ctx, n) {
            return None;
        }
        let most = self.win.max_window();
        let stats = self.stats.as_deref();
        let data = self.jumps.read(ctx, pos, n, most, stats).await?;
        if let Some(stats) = stats {
            stats.add_hit();
        }
        self.miss(pos, n);
        Some(data)
    }

    /// Extend the pipeline from its end (or `from` if empty): chunks below
    /// `need_until` are mandatory (always issued, budget force-acquired);
    /// chunks up to `need_until + window` are speculative (only while budget
    /// is available and fewer than `concurrency` requests are in flight).
    ///
    /// The window only sizes *speculative* chunks. Mandatory bytes go out in
    /// pieces of up to `request_size` even when the window is smaller,
    /// otherwise a small `max_readahead` would split one read into
    /// thousands of tiny requests (and tasks).
    fn issue(&mut self, ctx: &Ctx, from: u64, need_until: u64) {
        let mut next = self.chunks.back().map_or(from, |c| c.end);
        let ahead_until = self.win.ahead_until(need_until, ctx.size);
        let chunk = self.win.chunk_size(ctx.request_size as u64);
        let mut in_flight = self.chunks.iter().filter(|c| c.in_flight()).count();
        while let Some(planned) = plan_chunk(
            next,
            need_until,
            ahead_until,
            chunk,
            ctx.request_size as u64,
            ctx.size,
            in_flight,
            ctx.concurrency,
        ) {
            let len = planned.len;
            let fetch = if planned.mandatory {
                Fetch::spawn(ctx, next, len, ctx.budget.force_acquire(len))
            } else {
                match ctx.budget.try_acquire(len) {
                    Some(g) => {
                        if let Some(st) = &self.stats {
                            st.add_prefetched(len as u64);
                        }
                        Fetch::spawn_speculative(ctx, next, len, g)
                    }
                    None => break,
                }
            };
            self.chunks.push_back(fetch);
            next += len as u64;
            in_flight += 1;
        }
    }

    /// Book-keeping after a completed read ending at `end`: grow the window
    /// and top up the prefetch pipeline.
    fn after_read(&mut self, ctx: &Ctx, end: u64, n: u64) {
        let (set, sequential) = self.win.after_read(end, n);
        if let Some(s) = set
            && s.to != s.from
        {
            tracing::trace!(from = s.from, to = s.to, "readahead: window grows");
        }
        self.note_set(set);
        if !sequential {
            return;
        }
        if end < ctx.size {
            self.issue(ctx, end, end);
        }
    }

    /// Copy from the front of the pipeline into `dst`, starting at `cursor`,
    /// awaiting chunks still in flight. Fully consumed chunks are popped.
    async fn serve(&mut self, cursor: u64, dst: &mut [u8]) -> Result<usize> {
        let mut done = 0;
        while done < dst.len() {
            let at = cursor + done as u64;
            let Some(front) = self.chunks.front_mut() else {
                break;
            };
            if at < front.start || at >= front.end {
                break;
            }
            let end = front.end;
            let off = (at - front.start) as usize;
            let data = front.ready().await?;
            let take = (dst.len() - done).min(data.len() - off);
            dst[done..done + take].copy_from_slice(&data[off..off + take]);
            done += take;
            if at + take as u64 >= end {
                self.chunks.pop_front();
            }
        }
        Ok(done)
    }

    /// A direct fetch of `n` bytes that began at `begin` is done.
    fn fetched(&mut self, ctx: &Ctx, n: usize, begin: Instant) {
        if JumpAhead::applies(ctx, n) {
            self.jumps.took(begin.elapsed());
        }
    }

    async fn fill(&mut self, ctx: &Ctx, pos: u64, dst: &mut [u8]) -> Result<()> {
        let mut done = 0;
        loop {
            done += self.serve(pos + done as u64, &mut dst[done..]).await?;
            if done == dst.len() {
                return Ok(());
            }
            debug_assert!(self.chunks.is_empty(), "pipeline must be exhausted here");
            let cursor = pos + done as u64;
            let rest = &mut dst[done..];
            if self.win.window() == 0 || ctx.is_large(rest.len()) {
                // Random access, or too large to be worth staging: fetch
                // directly (in parallel parts when large).
                let (n, begin) = (rest.len(), Instant::now());
                ctx.fetch_into(cursor, rest).await?;
                self.fetched(ctx, n, begin);
                return Ok(());
            }
            self.issue(ctx, cursor, cursor + rest.len() as u64);
        }
    }

    pub(super) async fn read_into(&mut self, ctx: &Ctx, pos: u64, dst: &mut [u8]) -> Result<()> {
        if let Some(data) = self.jump(ctx, pos, dst.len()).await {
            dst.copy_from_slice(&data);
            self.after_read(ctx, pos + dst.len() as u64, dst.len() as u64);
            return Ok(());
        }
        self.observe(pos, dst.len());
        if let Err(e) = self.fill(ctx, pos, dst).await {
            self.chunks.clear();
            return Err(e);
        }
        self.after_read(ctx, pos + dst.len() as u64, dst.len() as u64);
        Ok(())
    }

    pub(super) async fn read_bytes(&mut self, ctx: &Ctx, pos: u64, n: usize) -> Result<Bytes> {
        match self.read_bytes_inner(ctx, pos, n).await {
            Ok(b) => {
                self.after_read(ctx, pos + n as u64, n as u64);
                Ok(b)
            }
            Err(e) => {
                self.chunks.clear();
                Err(e)
            }
        }
    }

    async fn read_bytes_inner(&mut self, ctx: &Ctx, pos: u64, n: usize) -> Result<Bytes> {
        if let Some(data) = self.jump(ctx, pos, n).await {
            return Ok(data);
        }
        self.observe(pos, n);
        if self.chunks.is_empty() {
            if self.win.window() == 0 || ctx.is_large(n) {
                // Direct fetch; the backend's buffer is returned as-is.
                let begin = Instant::now();
                let data = ctx.fetch(pos, n).await?;
                self.fetched(ctx, n, begin);
                return Ok(data);
            }
            self.issue(ctx, pos, pos + n as u64);
        }
        // Zero-copy when the read falls inside the front chunk.
        if let Some(front) = self.chunks.front_mut()
            && front.start <= pos
            && pos + n as u64 <= front.end
        {
            let end = front.end;
            let off = (pos - front.start) as usize;
            let out = front.ready().await?.slice(off..off + n);
            if pos + n as u64 == end {
                self.chunks.pop_front();
            }
            return Ok(out);
        }
        let mut buf = vec![0u8; n];
        self.fill(ctx, pos, &mut buf).await?;
        Ok(Bytes::from(buf))
    }

    #[cfg(test)]
    pub(super) fn max_window(&self) -> u64 {
        self.win.max_window()
    }

    #[cfg(test)]
    pub(super) fn window(&self) -> u64 {
        self.win.window()
    }

    #[cfg(test)]
    pub(super) fn buffered_chunks(&self) -> usize {
        self.chunks.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_sizing_follows_linux() {
        let ra = RaWindow::new(1, 1 << 20);
        // Small reads: 4x the rounded-up size.
        assert_eq!(ra.init_window(1000), 4096);
        // Medium reads: 2x.
        assert_eq!(ra.init_window(100 << 10), 256 << 10);
        // Large reads: max.
        assert_eq!(ra.init_window(512 << 10), 1 << 20);
        assert_eq!(ra.init_window(0), 4);
        assert_eq!(ra.next_window(4096), 16384);
        assert_eq!(ra.next_window(64 << 10), 128 << 10);
        assert_eq!(ra.next_window(512 << 10), 1 << 20);
        assert_eq!(ra.next_window(1 << 20), 1 << 20);
        let ra = RaWindow::new(256 << 10, 1 << 20);
        assert_eq!(ra.init_window(1), 256 << 10, "clamped to the minimum");
        let ra = RaWindow::new(10, 5);
        assert_eq!((ra.min_window(), ra.max_window()), (5, 5));
        assert_eq!(ra.init_window(usize::MAX), 5);
    }
}
