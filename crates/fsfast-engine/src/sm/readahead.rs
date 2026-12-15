//! Readahead window of the [`FileReader`](crate::FileReader): sequential
//! detection, Linux-style window growth and the planning of the next
//! prefetch chunk.
//!
//! `reader/readahead.rs` owns the chunks in flight, the memory budget and
//! the counters; it asks this state machine what the window is and which
//! chunk to issue next. Every change of the window is returned as a
//! [`WindowSet`] so the caller can count it exactly as before the
//! extraction (a set to the same value still counts as a set).
//!
//! The reader is owned by one task, so nothing here is shared between
//! threads.
//!
//! Self-contained (see `sm/mod.rs`).

/// The window was set (possibly to the value it already had).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WindowSet {
    /// The window before.
    pub(crate) from: u64,
    /// The window after.
    pub(crate) to: u64,
}

/// One chunk [`plan_chunk`] says to issue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Chunk {
    /// Bytes to fetch from the planning position.
    pub(crate) len: usize,
    /// Below the read's end: always issued, budget over-committed if needed.
    /// Otherwise speculative: only with budget available.
    pub(crate) mandatory: bool,
}

/// The window state: target bytes to keep prefetched beyond the read
/// position (0 = random mode, no prefetch), the end of the previous read
/// and the bytes consumed since the window last grew.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RaWindow {
    window: u64,
    last_end: Option<u64>,
    consumed: u64,
    /// The minimum asked for at construction (at least 1); `min_window` is
    /// this clamped to the current maximum, so raising the maximum again
    /// restores it.
    min_wanted: u64,
    min_window: u64,
    max_window: u64,
}

impl RaWindow {
    /// Bounds `[min_window, max_window]`, each at least 1, min at most max.
    pub(crate) fn new(min_window: u64, max_window: u64) -> Self {
        RaWindow {
            window: 0,
            last_end: None,
            consumed: 0,
            min_wanted: min_window.max(1),
            min_window: min_window.clamp(1, max_window.max(1)),
            max_window: max_window.max(1),
        }
    }

    /// Current window (0 = random mode).
    pub(crate) fn window(&self) -> u64 {
        self.window
    }

    /// End of the previous completed read.
    pub(crate) fn last_end(&self) -> Option<u64> {
        self.last_end
    }

    /// Lower bound of the window.
    #[cfg(test)]
    pub(crate) fn min_window(&self) -> u64 {
        self.min_window
    }

    /// Upper bound of the window.
    #[cfg(test)]
    pub(crate) fn max_window(&self) -> u64 {
        self.max_window
    }

    fn set(&mut self, w: u64) -> WindowSet {
        let s = WindowSet {
            from: self.window,
            to: w,
        };
        self.window = w;
        s
    }

    /// Change the upper bound of the window (at least 1). The lower bound
    /// stays at the minimum asked for, clamped to the new maximum; a window
    /// larger than the new maximum shrinks to it. Setting the current
    /// maximum again changes nothing.
    pub(crate) fn set_max_window(&mut self, max_window: u64) {
        let max = max_window.max(1);
        self.max_window = max;
        self.min_window = self.min_wanted.clamp(1, max);
        if self.window > max {
            self.window = max;
        }
    }

    /// Linux `get_init_ra_size`: 4x small reads, 2x medium ones, else max.
    pub(crate) fn init_window(&self, n: usize) -> u64 {
        let req = (n as u64)
            .max(1)
            .checked_next_power_of_two()
            .unwrap_or(u64::MAX);
        let max = self.max_window;
        let w = if req <= max / 32 {
            req * 4
        } else if req <= max / 4 {
            req * 2
        } else {
            max
        };
        w.clamp(self.min_window, max)
    }

    /// Linux `get_next_ra_size`: 4x while small, then 2x, capped.
    pub(crate) fn next_window(&self, cur: u64) -> u64 {
        let max = self.max_window;
        let w = if cur < max / 16 {
            cur.saturating_mul(4)
        } else if cur <= max / 2 {
            cur.saturating_mul(2)
        } else {
            max
        };
        w.min(max)
    }

    /// A read of `n` bytes inside the prefetched range: leave random mode.
    pub(crate) fn on_hit(&mut self, n: usize) -> Option<WindowSet> {
        (self.window == 0).then(|| self.set(self.init_window(n)))
    }

    /// A read of `n` bytes at `pos` outside the prefetched range: a read
    /// continuing the previous one (or the first read, at 0) starts
    /// sequential mode, anything else is random. A returned set with
    /// `to != 0` means sequential access was just detected.
    pub(crate) fn on_miss(&mut self, pos: u64, n: usize) -> Option<WindowSet> {
        let sequential = match self.last_end {
            Some(end) => end == pos,
            None => pos == 0,
        };
        if sequential {
            if self.window == 0 {
                let s = self.set(self.init_window(n));
                self.consumed = 0;
                return Some(s);
            }
            None
        } else {
            let s = self.set(0);
            self.consumed = 0;
            Some(s)
        }
    }

    /// A read of `n` bytes ending at `end` completed: remember the end and,
    /// in sequential mode, grow the window once half of it was consumed.
    /// Returns the set (if any) and whether sequential mode is on (then
    /// the caller tops up the pipeline).
    pub(crate) fn after_read(&mut self, end: u64, n: u64) -> (Option<WindowSet>, bool) {
        self.last_end = Some(end);
        if self.window == 0 {
            return (None, false);
        }
        self.consumed += n;
        let mut set = None;
        if self.consumed >= self.window / 2 {
            set = Some(self.set(self.next_window(self.window)));
            self.consumed = 0;
        }
        (set, true)
    }

    /// Size of a speculative chunk: the request size, at most the window
    /// (but at least the minimum window), at least 1.
    pub(crate) fn chunk_size(&self, request_size: u64) -> u64 {
        request_size.min(self.window.max(self.min_window)).max(1)
    }

    /// Prefetch target for a read needing bytes up to `need_until`.
    pub(crate) fn ahead_until(&self, need_until: u64, size: u64) -> u64 {
        need_until.saturating_add(self.window).min(size)
    }
}

/// The next chunk to issue at `next`, or `None` when the pipeline is
/// full. Chunks below `need_until` are mandatory and go out in pieces of up
/// to `request_size` even when the window is smaller (a small window must
/// not split one read into thousands of tiny requests); chunks up to
/// `ahead_until` are speculative, `chunk` bytes each, and only while fewer
/// than `concurrency` chunks are in flight.
#[allow(clippy::too_many_arguments)]
pub(crate) fn plan_chunk(
    next: u64,
    need_until: u64,
    ahead_until: u64,
    chunk: u64,
    request_size: u64,
    size: u64,
    in_flight: usize,
    concurrency: usize,
) -> Option<Chunk> {
    if next >= ahead_until {
        return None;
    }
    let mandatory = next < need_until;
    if !mandatory && in_flight >= concurrency {
        return None;
    }
    let want = if mandatory {
        chunk.max((need_until - next).min(request_size))
    } else {
        chunk
    };
    Some(Chunk {
        len: want.min(size - next) as usize,
        mandatory,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sequential_then_random() {
        let mut w = RaWindow::new(1, 1 << 20);
        let s = w.on_miss(0, 1000).unwrap();
        assert_eq!((s.from, s.to), (0, 4096));
        assert_eq!(w.after_read(1000, 1000), (None, true));
        assert_eq!(
            w.after_read(3000, 2000),
            (
                Some(WindowSet {
                    from: 4096,
                    to: 16384
                }),
                true
            )
        );
        assert_eq!(w.on_miss(3000, 10), None, "still sequential");
        let s = w.on_miss(99, 10).unwrap();
        assert_eq!(s.to, 0, "random");
        assert_eq!(w.after_read(109, 10), (None, false));
    }

    #[test]
    fn set_max_window_shrinks_current_window() {
        let mut w = RaWindow::new(100, 1 << 20);
        w.on_miss(0, 300_000).unwrap();
        assert_eq!(w.window(), 1 << 20);
        w.set_max_window(1 << 18);
        assert_eq!((w.window(), w.max_window()), (1 << 18, 1 << 18));
        // A smaller window is left alone; the minimum follows the maximum.
        let mut w = RaWindow::new(1 << 16, 1 << 20);
        w.on_miss(0, 10).unwrap();
        assert_eq!(w.window(), 1 << 16);
        w.set_max_window(1 << 18);
        assert_eq!((w.window(), w.min_window()), (1 << 16, 1 << 16));
        w.set_max_window(1 << 10);
        assert_eq!(
            (w.window(), w.min_window(), w.max_window()),
            (1 << 10, 1 << 10, 1 << 10)
        );
        // Raising it again restores the wanted minimum; the window stays.
        w.set_max_window(1 << 20);
        assert_eq!(
            (w.window(), w.min_window(), w.max_window()),
            (1 << 10, 1 << 16, 1 << 20)
        );
        // Same value: nothing changes. Zero is treated as 1.
        let before = w.clone();
        w.set_max_window(1 << 20);
        assert_eq!(w, before);
        w.set_max_window(0);
        assert_eq!((w.window(), w.min_window(), w.max_window()), (1, 1, 1));
    }

    #[test]
    fn mandatory_chunks_are_request_sized() {
        // Window 1: the mandatory part still goes out in request-size pieces.
        let c = plan_chunk(0, 100, 101, 1, 64, 1000, 0, 1).unwrap();
        assert_eq!(
            c,
            Chunk {
                len: 64,
                mandatory: true
            }
        );
        let c = plan_chunk(100, 100, 101, 1, 64, 1000, 5, 1);
        assert_eq!(c, None, "speculative needs a free slot");
        let c = plan_chunk(100, 100, 101, 1, 64, 1000, 0, 1).unwrap();
        assert_eq!(
            c,
            Chunk {
                len: 1,
                mandatory: false
            }
        );
        assert_eq!(
            plan_chunk(990, 995, 1000, 64, 64, 1000, 0, 1).unwrap().len,
            10
        );
    }
}
