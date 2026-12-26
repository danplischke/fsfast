//! Pipelined file handles.
//!
//! **Reads.** [`ReadPipeline`] keeps a window of READ requests in flight
//! (slow start: it begins with a few requests and grows by one per full
//! reply, OpenSSH-style, up to `max_inflight`), so a transfer fills the
//! bandwidth-delay product without overshooting small files. Replies may
//! arrive in any order and are emitted strictly in offset order; a short
//! reply (fewer bytes than asked, not at EOF) queues a request for the rest
//! ahead of new reads. `read_at` assembles the chunks into one buffer
//! allocated once for the whole range, or returns the reply's buffer
//! untouched when one READ covers the range. Concurrent `read_at` calls on
//! one handle simply share the session's request map. The learned window
//! is kept per handle, so consecutive reads do not restart slow start.
//!
//! **Writes.** [`SftpWriteHandle`] slices large writes into WRITE requests
//! without copying (small writes are gathered into one chunk), keeps up to
//! `max_inflight` WRITEs in flight, and checks their statuses as the window
//! advances; `flush`/`close` wait for all of them. `close` issues
//! `fsync@openssh.com` first only when `fsync_on_close` is set. `abort`
//! removes a file it created or truncated, and truncates an append back to
//! its original length.

use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::task::{Context, Poll};

use bytes::{Bytes, BytesMut};
use futures::StreamExt;
use futures::stream::FuturesUnordered;
use tokio::sync::{Semaphore, SemaphorePermit};

use fsfast_core::{
    Error, ErrorKind, FileInfo, IoHints, ReadHandle, Result, WriteHandle, async_trait,
};
use fsfast_engine::stats::{OpKind, RequestRecord, Stats};

use crate::pool::Lease;
use crate::proto::{FileAttributes, Payload, Request};
use crate::session::{PendingCall, RawReply, ReadReply, Session, read_reply, status_reply};

/// Requests a transfer starts with before slow start grows the window.
pub const INITIAL_WINDOW: usize = 8;

/// One READ in flight.
struct ReadFut<'a> {
    off: u64,
    len: u32,
    /// Issued past the expected end (see [`ReadPipeline::hint`]).
    probe: bool,
    call: PendingCall,
    /// This READ's share of the handle's budget, returned with the reply.
    _permit: Option<SemaphorePermit<'a>>,
}

impl Future for ReadFut<'_> {
    type Output = (u64, u32, bool, Result<RawReply>);

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let (off, len, probe) = (self.off, self.len, self.probe);
        Pin::new(&mut self.call)
            .poll(cx)
            .map(|r| (off, len, probe, r))
    }
}

/// Streams `[start, end)` of an open file in order, with READ requests
/// pipelined.
pub struct ReadPipeline<'a> {
    session: &'a Session,
    handle: &'a Bytes,
    path: &'a str,
    chunk: usize,
    window: &'a AtomicUsize,
    max_window: usize,
    next: u64,
    end: u64,
    /// Where the data is expected to end (the size seen at open time).
    /// Requests up to it are pipelined freely; past it, at most one
    /// "probe" READ is in flight at a time, so reading to EOF costs no
    /// extra round trip for a file of the expected size (the probe goes
    /// out with the other requests and comes back EOF) and only a few
    /// wasted requests for a file that grew or reports size 0 (/proc).
    hint: u64,
    probes: usize,
    emit: u64,
    eof: Option<u64>,
    redo: VecDeque<(u64, u32)>,
    inflight: FuturesUnordered<ReadFut<'a>>,
    done: BTreeMap<u64, Payload>,
    /// READs in flight over all pipelines of one handle (see
    /// [`SftpReadHandle`]); `None`: only this pipeline's window limits.
    budget: Option<&'a Semaphore>,
}

impl<'a> ReadPipeline<'a> {
    /// A pipeline over `[start, end)` of `handle`. `window` holds the
    /// learned window size and is updated as the transfer runs.
    pub fn new(
        session: &'a Session,
        handle: &'a Bytes,
        path: &'a str,
        start: u64,
        end: u64,
        window: &'a AtomicUsize,
        max_window: usize,
    ) -> Self {
        ReadPipeline {
            session,
            handle,
            path,
            chunk: session.read_chunk().max(1),
            window,
            max_window: max_window.max(1),
            next: start,
            end,
            hint: end,
            probes: 0,
            emit: start,
            eof: None,
            redo: VecDeque::new(),
            inflight: FuturesUnordered::new(),
            done: BTreeMap::new(),
            budget: None,
        }
    }

    /// Take a permit of `budget` for every READ, so that concurrent
    /// pipelines together keep at most its size in flight.
    pub(crate) fn with_budget(mut self, budget: &'a Semaphore) -> Self {
        self.budget = Some(budget);
        self
    }

    /// Read until the server reports EOF (up to `end`), expecting the data
    /// to end at `hint`; see the `hint` field.
    pub fn until_eof(mut self, hint: u64) -> Self {
        self.hint = hint.clamp(self.next, self.end);
        self
    }

    fn limit(&self) -> u64 {
        self.eof.map_or(self.end, |e| e.min(self.end))
    }

    fn issue(
        &mut self,
        off: u64,
        len: u32,
        probe: bool,
        permit: Option<SemaphorePermit<'a>>,
    ) -> Result<()> {
        let call = self.session.start_call(&Request::Read {
            handle: self.handle.clone(),
            offset: off,
            len,
        })?;
        if probe {
            self.probes += 1;
        }
        self.inflight.push(ReadFut {
            off,
            len,
            probe,
            call,
            _permit: permit,
        });
        Ok(())
    }

    /// A permit of the shared budget for one more READ: `Ok(None)` without
    /// a budget, `Err(())` when none is free and this pipeline already has
    /// READs out (it will be back when one of them returns). A pipeline
    /// with nothing in flight waits for one, so it always makes progress.
    async fn permit(&self) -> Result<Option<SemaphorePermit<'a>>, ()> {
        let Some(b) = self.budget else {
            return Ok(None);
        };
        match b.try_acquire() {
            Ok(p) => Ok(Some(p)),
            Err(_) if self.inflight.is_empty() => Ok(b.acquire().await.ok()),
            Err(_) => Err(()),
        }
    }

    async fn fill(&mut self) -> Result<()> {
        let window = self
            .window
            .load(Ordering::Relaxed)
            .clamp(1, self.max_window);
        while self.inflight.len() < window {
            // Drop queued "rest" requests that start past the end.
            while self
                .redo
                .front()
                .is_some_and(|(off, _)| *off >= self.limit())
            {
                self.redo.pop_front();
            }
            if let Some(&(off, len)) = self.redo.front() {
                let Ok(permit) = self.permit().await else {
                    break;
                };
                self.redo.pop_front();
                self.issue(off, len, false, permit)?;
                continue;
            }
            let limit = self.limit();
            if self.next >= limit {
                break;
            }
            let probe = self.next >= self.hint;
            if probe && self.probes > 0 {
                break;
            }
            let Ok(permit) = self.permit().await else {
                break;
            };
            // A READ inside the expected size stops at `hint`, so the probe
            // goes out at the expected end in the same round trip. Without
            // this a whole-file read of a file smaller than a chunk asked for
            // a full chunk, got a short reply and needed a third round trip
            // (after STAT+OPEN and READ) for a "fetch the rest" READ that
            // only returned EOF.
            let mut len = (limit - self.next).min(self.chunk as u64);
            if !probe {
                len = len.min(self.hint - self.next);
            }
            let len = len as u32;
            let off = self.next;
            self.next += u64::from(len);
            self.issue(off, len, probe, permit)?;
        }
        Ok(())
    }

    /// The next chunk in offset order, `None` at the end of the range (or
    /// of the file).
    pub async fn next_chunk(&mut self) -> Result<Option<Payload>> {
        loop {
            if self.emit >= self.limit() {
                return Ok(None);
            }
            if let Some(p) = self.done.remove(&self.emit) {
                self.emit += p.len() as u64;
                return Ok(Some(p));
            }
            self.fill().await?;
            let next = match self.session.request_timeout() {
                Some(d) => tokio::time::timeout(d, self.inflight.next())
                    .await
                    .map_err(|_| Error::timeout(format!("SFTP READ timed out after {d:?}")))?,
                None => self.inflight.next().await,
            };
            let Some((off, len, probe, reply)) = next else {
                // Nothing in flight and nothing to emit: the range ended
                // (EOF) or the bookkeeping lost track, which must not hang.
                if self.emit >= self.limit() {
                    return Ok(None);
                }
                return Err(Error::protocol(format!(
                    "read of {} stalled at offset {}",
                    self.path, self.emit
                )));
            };
            if probe {
                self.probes -= 1;
            }
            match read_reply(reply?, self.path)? {
                ReadReply::Data(mut p) => {
                    let n = p.len();
                    if n == 0 {
                        // A zero-length DATA would make no progress; treat it
                        // like EOF at this offset.
                        self.eof = Some(self.eof.map_or(off, |e| e.min(off)));
                        continue;
                    }
                    if n > len as usize {
                        // More than asked for: keep what was requested.
                        p.truncate(len as usize);
                    }
                    let n = p.len();
                    if n < len as usize {
                        // Short read: fetch the rest before anything newer.
                        self.redo.push_front((off + n as u64, len - n as u32));
                    } else {
                        let w = self.window.load(Ordering::Relaxed);
                        if w < self.max_window {
                            self.window.store(w + 1, Ordering::Relaxed);
                        }
                        if probe {
                            // The file is larger than expected (it grew, or
                            // reports a wrong size): pipeline a window's
                            // worth past this point again.
                            let more = (self.chunk as u64).saturating_mul(w.max(1) as u64);
                            self.hint = self.next.saturating_add(more).min(self.end);
                        }
                    }
                    if off >= self.emit {
                        self.done.insert(off, p);
                    }
                }
                ReadReply::Eof => {
                    self.eof = Some(self.eof.map_or(off, |e| e.min(off)));
                }
            }
        }
    }

    /// Read the whole range into one buffer (zero-copy when a single reply
    /// covers it).
    pub async fn collect(mut self) -> Result<Bytes> {
        // Capacity from the expected size (`end` may be unbounded).
        let want = self.hint.saturating_sub(self.emit) as usize;
        let Some(first) = self.next_chunk().await? else {
            return Ok(Bytes::new());
        };
        // When `first` covers the expected range this returns at once
        // (bounded) or after the probe READ that went out with it.
        let Some(second) = self.next_chunk().await? else {
            return Ok(first.into_bytes());
        };
        let mut buf = BytesMut::with_capacity(want.max(first.len() + second.len()));
        first.copy_to(&mut buf);
        second.copy_to(&mut buf);
        while let Some(c) = self.next_chunk().await? {
            c.copy_to(&mut buf);
        }
        Ok(buf.freeze())
    }

    /// Read the range straight into `dst` (at most `dst.len()` bytes;
    /// fewer only at the end of the file): each READ reply's data is copied
    /// once, to its place, instead of into a buffer of the whole range that
    /// the caller then copies again.
    pub async fn collect_into(mut self, dst: &mut [u8]) -> Result<usize> {
        let mut filled = 0usize;
        // Chunks come in offset order, without gaps.
        while let Some(chunk) = self.next_chunk().await? {
            for part in chunk.chunks() {
                let room = dst.len() - filled;
                let take = part.len().min(room);
                dst[filled..filled + take].copy_from_slice(&part[..take]);
                filled += take;
            }
            if filled == dst.len() {
                break;
            }
        }
        Ok(filled)
    }
}

/// READ-window observations of one filesystem's handles (a tuner signal;
/// recording it does not change the window).
#[derive(Debug, Default)]
pub(crate) struct WindowStats {
    max: AtomicU64,
    last: AtomicU64,
}

impl WindowStats {
    fn note(&self, w: usize) {
        let w = w as u64;
        self.max.fetch_max(w, Ordering::Relaxed);
        self.last.store(w, Ordering::Relaxed);
    }

    /// `(largest window, window of the latest finished read)`.
    pub(crate) fn get(&self) -> (u64, u64) {
        (
            self.max.load(Ordering::Relaxed),
            self.last.load(Ordering::Relaxed),
        )
    }
}

/// A file opened for reading.
pub struct SftpReadHandle {
    lease: Lease,
    handle: Bytes,
    info: FileInfo,
    window: AtomicUsize,
    max_inflight: usize,
    closed: AtomicBool,
    stats: Arc<Stats>,
    /// Where finished reads report their window (`None` in unit tests).
    windows: Option<Arc<WindowStats>>,
    /// The size last observed (at open, then by [`ReadHandle::current_size`]);
    /// where `read_at` expects the data to end, so reads inside the file
    /// are fully pipelined and only reads past it probe for more.
    known_size: AtomicU64,
    /// READs in flight over all of this handle's pipelines: `max_inflight`
    /// is a per-transfer cap, and callers that split one large read into
    /// many concurrent `read_at` calls (fsfast-py's direct `cat_file` and
    /// guarded `cat_ranges` fan out by the filesystem's batch concurrency,
    /// 64) would otherwise multiply it by their fan-out.
    budget: Semaphore,
    /// Concurrent `read_at` calls (the handle's `io_hints().max_concurrency`):
    /// each assembles its range in one buffer, so this bounds the memory a
    /// wide fan-out holds while it waits for its share of `budget`.
    calls: Semaphore,
}

/// How far `current_size` reads to find the length of a file that reports
/// size 0 (`/proc`, `/sys`); bounds the probe on endless files such as
/// `/dev/zero`, which also report 0.
const PROBE_LIMIT: u64 = 8 << 20;

impl std::fmt::Debug for SftpReadHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SftpReadHandle")
            .field("path", &self.info.name)
            .field("size", &self.info.size)
            .field("session", &self.lease.label())
            .finish()
    }
}

impl SftpReadHandle {
    pub(crate) fn new(
        lease: Lease,
        handle: Bytes,
        info: FileInfo,
        max_inflight: usize,
        stats: Arc<Stats>,
    ) -> Self {
        SftpReadHandle {
            lease,
            handle,
            known_size: AtomicU64::new(info.size),
            info,
            window: AtomicUsize::new(INITIAL_WINDOW.min(max_inflight)),
            max_inflight,
            closed: AtomicBool::new(false),
            stats,
            windows: None,
            budget: Semaphore::new(max_inflight.max(1)),
            calls: Semaphore::new(read_at_calls(max_inflight)),
        }
    }

    /// Report finished reads' windows to `w`.
    pub(crate) fn with_window_stats(mut self, w: Arc<WindowStats>) -> Self {
        self.windows = Some(w);
        self
    }

    /// The session the handle lives on.
    pub fn session(&self) -> &Session {
        &self.lease
    }

    /// The server's handle.
    pub fn raw_handle(&self) -> &Bytes {
        &self.handle
    }

    /// A pipeline from `start` up to `end` (`None`: no limit) that reads
    /// until the server reports EOF instead of stopping at the size seen
    /// at open time, as paramiko does: files that report size 0 (`/proc`,
    /// `/sys`, some FUSE mounts), grew or shrank since open read correctly.
    pub fn pipeline_to_eof(&self, start: u64, end: Option<u64>) -> ReadPipeline<'_> {
        let end = end.unwrap_or(u64::MAX);
        ReadPipeline::new(
            &self.lease,
            &self.handle,
            &self.info.name,
            start.min(end),
            end,
            &self.window,
            self.max_inflight,
        )
        .with_budget(&self.budget)
        .until_eof(self.info.size.min(end))
    }

    fn check_open(&self) -> Result<()> {
        if self.closed.load(Ordering::Acquire) {
            return Err(
                Error::invalid_input("read on a closed SFTP handle").with_path(&self.info.name)
            );
        }
        Ok(())
    }

    /// A pipeline over `[start, end)` (clamped to the size at open time).
    pub fn pipeline(&self, start: u64, end: u64) -> ReadPipeline<'_> {
        let end = end.min(self.info.size);
        ReadPipeline::new(
            &self.lease,
            &self.handle,
            &self.info.name,
            start.min(end),
            end,
            &self.window,
            self.max_inflight,
        )
        .with_budget(&self.budget)
    }
}

/// Concurrent `read_at` calls one handle serves (and advertises as its
/// `io_hints().max_concurrency`): a few calls of 16 chunks keep the window
/// full.
fn read_at_calls(max_inflight: usize) -> usize {
    (max_inflight / 16).max(2)
}

#[async_trait]
impl ReadHandle for SftpReadHandle {
    fn info(&self) -> &FileInfo {
        &self.info
    }

    fn io_hints(&self) -> IoHints {
        let chunk = self.lease.read_chunk();
        IoHints {
            // Each read_at pipelines internally; a few concurrent read_at
            // calls of 16 chunks keep the window full.
            request_size: chunk * 16,
            max_concurrency: read_at_calls(self.max_inflight),
            coalesce_gap: chunk as u64,
            max_coalesced: (chunk * 32) as u64,
        }
    }

    /// Reads go to the file's *current* end, like paramiko's `SFTPFile`
    /// (which fsspec's `SFTPFileSystem.open` returns): the pipeline reads
    /// until the server reports EOF rather than stopping at the size seen
    /// at open, so files that report size 0 (`/proc`), grew or shrank return
    /// what is there (fewer than `len` bytes only at EOF). Inside the known
    /// size this costs nothing extra; past it, one probe READ at a time.
    async fn read_at(&self, offset: u64, len: usize) -> Result<Bytes> {
        self.check_open()?;
        if len == 0 {
            return Ok(Bytes::new());
        }
        // File offsets are signed 64-bit on the wire (OpenSSH answers
        // "bad message" past `i64::MAX`): nothing lives there.
        let end = offset.saturating_add(len as u64).min(i64::MAX as u64);
        if offset >= end {
            return Ok(Bytes::new());
        }
        // Wait for a turn before anything is allocated (see `calls`).
        let _turn = self
            .calls
            .acquire()
            .await
            .map_err(|_| Error::invalid_input("read on a closed SFTP handle"))?;
        let known = self.known_size.load(Ordering::Relaxed);
        let t = tokio::time::Instant::now();
        let (r, ttfb) = crate::ttfb::scope(
            ReadPipeline::new(
                &self.lease,
                &self.handle,
                &self.info.name,
                offset,
                end,
                &self.window,
                self.max_inflight,
            )
            .with_budget(&self.budget)
            .until_eof(known.min(end))
            .collect(),
        )
        .await;
        // F-a0-004: one record per (pipelined) read_at, with its payload.
        // The latency covers the whole pipeline; the TTFB is its first READ
        // reply's (from that READ's send).
        self.stats.record(&RequestRecord {
            bytes_in: r.as_ref().map_or(0, |b| b.len() as u64),
            ttfb,
            ..RequestRecord::new(OpKind::Read, t.elapsed(), r.is_ok())
        });
        if let Ok(b) = &r {
            self.stats.add_bytes_read(b.len() as u64);
        }
        if let Some(w) = &self.windows {
            w.note(self.window.load(Ordering::Relaxed));
        }
        r
    }

    fn fills_caller_buffers(&self) -> bool {
        true
    }

    /// [`ReadHandle::read_at`] into caller memory: the same pipeline (to
    /// the file's current end), one copy per READ reply.
    async fn read_at_into(&self, offset: u64, dst: &mut [u8]) -> Result<usize> {
        self.check_open()?;
        let end = offset.saturating_add(dst.len() as u64).min(i64::MAX as u64);
        if dst.is_empty() || offset >= end {
            return Ok(0);
        }
        let _turn = self
            .calls
            .acquire()
            .await
            .map_err(|_| Error::invalid_input("read on a closed SFTP handle"))?;
        let known = self.known_size.load(Ordering::Relaxed);
        let t = tokio::time::Instant::now();
        let (r, ttfb) = crate::ttfb::scope(
            ReadPipeline::new(
                &self.lease,
                &self.handle,
                &self.info.name,
                offset,
                end,
                &self.window,
                self.max_inflight,
            )
            .with_budget(&self.budget)
            .until_eof(known.min(end))
            .collect_into(&mut dst[..(end - offset) as usize]),
        )
        .await;
        self.stats.record(&RequestRecord {
            bytes_in: r.as_ref().map_or(0, |n| *n as u64),
            ttfb,
            ..RequestRecord::new(OpKind::Read, t.elapsed(), r.is_ok())
        });
        if let Ok(n) = &r {
            self.stats.add_bytes_read(*n as u64);
        }
        if let Some(w) = &self.windows {
            w.note(self.window.load(Ordering::Relaxed));
        }
        r
    }

    /// `fstat` on the open handle: files can grow or shrink while open.
    /// Files that report size 0 (`/proc`, `/sys`) are measured by reading
    /// them to EOF (at most [`PROBE_LIMIT`] bytes), since the server cannot
    /// say how long they are.
    async fn current_size(&self) -> Result<Option<u64>> {
        self.check_open()?;
        let attrs = self.lease.fstat(&self.handle, &self.info.name).await?;
        let mut size = attrs.size.unwrap_or(0);
        if size == 0 {
            let mut p = self.pipeline_to_eof(0, Some(PROBE_LIMIT));
            while let Some(c) = p.next_chunk().await? {
                size += c.len() as u64;
            }
        }
        self.known_size.store(size, Ordering::Relaxed);
        Ok(Some(size))
    }

    async fn read_ranges(&self, ranges: &[std::ops::Range<u64>]) -> Result<Vec<Bytes>> {
        // Ranges past the size known so far may hold data added since.
        let mut size = self.known_size.load(Ordering::Relaxed);
        if ranges.iter().any(|r| r.end > size) {
            size = self.current_size().await?.unwrap_or(size);
        }
        fsfast_core::read_ranges_coalesced_within(self, ranges, size).await
    }

    async fn close(&self) -> Result<()> {
        if self.closed.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        self.lease.close(self.handle.clone(), &self.info.name).await
    }
}

impl Drop for SftpReadHandle {
    fn drop(&mut self) {
        if !self.closed.load(Ordering::Acquire) {
            self.lease.close_nowait(self.handle.clone());
        }
    }
}

/// What `abort` undoes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Undo {
    /// Remove the file (it was created or truncated by this handle).
    Remove,
    /// Truncate back to this length (an append to an existing file).
    Truncate(u64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WState {
    Open,
    Closed,
    /// Closed, but a WRITE, FSYNC or CLOSE failed.
    Failed,
    Aborted,
}

/// A file opened for writing.
pub struct SftpWriteHandle {
    lease: Lease,
    handle: Bytes,
    path: String,
    chunk: usize,
    max_inflight: usize,
    /// Full chunks waiting for window space (zero-copy slices).
    queue: VecDeque<Bytes>,
    /// Partial chunk being gathered from small writes.
    buf: BytesMut,
    offset: u64,
    written: u64,
    /// WRITEs awaiting their status, with their payload length and when
    /// they were sent (for [`Stats::record`]).
    inflight: VecDeque<(PendingCall, u64, tokio::time::Instant)>,
    error: Option<(ErrorKind, String)>,
    state: WState,
    undo: Undo,
    fsync: bool,
    stats: Arc<Stats>,
}

impl std::fmt::Debug for SftpWriteHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SftpWriteHandle")
            .field("path", &self.path)
            .field("written", &self.written)
            .field("state", &self.state)
            .finish()
    }
}

impl SftpWriteHandle {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        lease: Lease,
        handle: Bytes,
        path: String,
        start_offset: u64,
        undo: Undo,
        max_inflight: usize,
        fsync: bool,
        stats: Arc<Stats>,
    ) -> Self {
        let chunk = lease.write_chunk().max(1);
        SftpWriteHandle {
            lease,
            handle,
            path,
            chunk,
            max_inflight: max_inflight.max(1),
            queue: VecDeque::new(),
            buf: BytesMut::new(),
            offset: start_offset,
            written: 0,
            inflight: VecDeque::new(),
            error: None,
            state: WState::Open,
            undo,
            fsync,
            stats,
        }
    }

    fn sticky(&self) -> Result<()> {
        match &self.error {
            Some((k, m)) => Err(Error::new(*k, m.clone()).with_path(&self.path)),
            None => Ok(()),
        }
    }

    fn record(&mut self, e: Error) -> Error {
        if self.error.is_none() {
            self.error = Some((e.kind(), e.message().to_owned()));
        }
        e
    }

    /// Wait for the oldest WRITE. Cancel-safe: the call stays queued until
    /// its reply has arrived, so a cancelled `write` never loses a WRITE
    /// status (which would let `close` report success after a failed WRITE).
    async fn reap_one(&mut self) -> Result<()> {
        let timeout = self.lease.request_timeout();
        let Some((call, len, sent)) = self.inflight.front_mut() else {
            return Ok(());
        };
        let (len, sent) = (*len, *sent);
        let (reply, ttfb) = crate::ttfb::scope(async {
            match timeout {
                Some(d) => tokio::time::timeout(d, call).await.unwrap_or_else(|_| {
                    Err(Error::timeout(format!("SFTP WRITE timed out after {d:?}")))
                }),
                None => call.await,
            }
        })
        .await;
        // No await between the completion and the removal.
        self.inflight.pop_front();
        let r = reply.and_then(|r| status_reply(r, "write", &self.path));
        // F-a0-004: one wire request per WRITE. Statuses are reaped lazily
        // (oldest first, when the window is full or on drain), so the
        // latency is an upper bound. The TTFB is exact: from queueing the
        // WRITE to its reply's arrival at the reader task.
        let latency = sent.elapsed();
        self.stats.record(&RequestRecord {
            bytes_out: if r.is_ok() { len } else { 0 },
            ttfb,
            ..RequestRecord::new(OpKind::Write, latency, r.is_ok())
        });
        r.map_err(|e| self.record(e))
    }

    /// Send queued chunks, waiting for window space as needed. Cancel-safe:
    /// a chunk leaves the queue only once its request is queued.
    async fn pump(&mut self) -> Result<()> {
        while let Some(data) = self.queue.front().cloned() {
            while self.inflight.len() >= self.max_inflight {
                self.reap_one().await?;
            }
            let len = data.len() as u64;
            // Before the WRITE is queued, as the TTFB is: a thread that is
            // preempted in between must not make the latency the shorter one.
            let sent = tokio::time::Instant::now();
            let call = self
                .lease
                .start_call(&Request::Write {
                    handle: self.handle.clone(),
                    offset: self.offset,
                    data,
                })
                .map_err(|e| self.record(e))?;
            self.queue.pop_front();
            self.offset += len;
            self.stats.add_bytes_written(len);
            self.inflight.push_back((call, len, sent));
        }
        // Collect statuses that are already there without waiting.
        Ok(())
    }

    async fn drain(&mut self) -> Result<()> {
        if !self.buf.is_empty() {
            let b = self.buf.split().freeze();
            self.queue.push_back(b);
        }
        self.pump().await?;
        while !self.inflight.is_empty() {
            self.reap_one().await?;
        }
        Ok(())
    }

    fn check_open(&self) -> Result<()> {
        match self.state {
            WState::Open => Ok(()),
            WState::Closed | WState::Failed => {
                Err(Error::invalid_input("write to a closed file").with_path(&self.path))
            }
            WState::Aborted => {
                Err(Error::invalid_input("write to an aborted file").with_path(&self.path))
            }
        }
    }
}

#[async_trait]
impl WriteHandle for SftpWriteHandle {
    async fn write(&mut self, data: Bytes) -> Result<()> {
        self.check_open()?;
        self.sticky()?;
        if data.is_empty() {
            return Ok(());
        }
        self.written += data.len() as u64;
        let mut data = data;
        if !self.buf.is_empty() {
            let take = (self.chunk - self.buf.len()).min(data.len());
            self.buf.extend_from_slice(&data.split_to(take));
            if self.buf.len() == self.chunk {
                let b = self.buf.split().freeze();
                self.queue.push_back(b);
            }
        }
        while data.len() >= self.chunk {
            self.queue.push_back(data.split_to(self.chunk));
        }
        if !data.is_empty() {
            self.buf.extend_from_slice(&data);
        }
        self.pump().await
    }

    async fn flush(&mut self) -> Result<()> {
        self.check_open()?;
        self.sticky()?;
        self.drain().await
    }

    async fn close(&mut self) -> Result<()> {
        match self.state {
            WState::Closed => return Ok(()),
            WState::Failed => return self.sticky(),
            WState::Aborted => {
                return Err(Error::invalid_input("close of an aborted file").with_path(&self.path));
            }
            WState::Open => {}
        }
        self.sticky()?;
        if !self.buf.is_empty() {
            let b = self.buf.split().freeze();
            self.queue.push_back(b);
        }
        self.pump().await?;
        // The server handles requests in order, so FSYNC and CLOSE can go
        // out right behind the last WRITEs: closing costs one round trip,
        // not two. Every WRITE status is still checked.
        let fsync = if self.fsync {
            Some(
                self.lease
                    .start_call(&Request::Extended(crate::proto::ExtRequest::Fsync {
                        handle: self.handle.clone(),
                    }))
                    .map_err(|e| self.record(e))?,
            )
        } else {
            None
        };
        let close = self
            .lease
            .start_call(&Request::Close {
                handle: self.handle.clone(),
            })
            .map_err(|e| self.record(e))?;
        // From here on the server handle is (being) released. Until every
        // reply is checked the handle counts as failed with a "close
        // interrupted" error: if this future is dropped (cancelled) at one
        // of the awaits below, a later close() must not report success
        // for WRITEs whose statuses were never seen, and abort() must
        // still undo the partial file.
        self.state = WState::Failed;
        self.error = Some((
            ErrorKind::Cancelled,
            "close was interrupted before the server confirmed every write; \
             the file may be incomplete"
                .to_owned(),
        ));
        let mut first_err = None;
        while !self.inflight.is_empty() {
            if let Err(e) = self.reap_one().await {
                first_err.get_or_insert(e);
            }
        }
        if let Some(f) = fsync {
            let r = self
                .lease
                .finish(f)
                .await
                .and_then(|r| status_reply(r, "fsync", &self.path));
            if let Err(e) = r {
                first_err.get_or_insert(e);
            }
        }
        let r = self
            .lease
            .finish(close)
            .await
            .and_then(|r| status_reply(r, "close", &self.path));
        if let Err(e) = r {
            first_err.get_or_insert(e);
        }
        self.error = None;
        match first_err {
            None => {
                self.state = WState::Closed;
                Ok(())
            }
            Some(e) => {
                // A failed close cannot be retried (the handle is gone):
                // later close() calls report the same error (the state
                // stays Failed).
                Err(self.record(e))
            }
        }
    }

    async fn abort(&mut self) -> Result<()> {
        match self.state {
            WState::Open => {}
            WState::Failed => {
                // The handle is closed already; still undo the partial file.
                self.state = WState::Aborted;
                return self.undo_closed().await;
            }
            WState::Closed | WState::Aborted => return Ok(()),
        }
        self.state = WState::Aborted;
        self.queue.clear();
        self.buf.clear();
        // The server handles requests in order: pending WRITEs complete
        // before the undo below, so their replies can be ignored.
        self.inflight.clear();
        let s = &self.lease;
        if let Undo::Truncate(len) = self.undo {
            let t = s.start_call(&Request::Fsetstat {
                handle: self.handle.clone(),
                attrs: FileAttributes::with_size(len),
            });
            let c = s.start_call(&Request::Close {
                handle: self.handle.clone(),
            });
            let truncated = match t {
                Ok(t) => s
                    .finish(t)
                    .await
                    .and_then(|r| status_reply(r, "truncate", &self.path)),
                Err(e) => Err(e),
            };
            if let Ok(c) = c {
                let _ = s.finish(c).await;
            }
            return truncated;
        }
        let c = s.start_call(&Request::Close {
            handle: self.handle.clone(),
        });
        let rm = s.start_call(&Request::Remove {
            path: Bytes::copy_from_slice(self.path.as_bytes()),
        });
        if let Ok(c) = c {
            let _ = s.finish(c).await;
        }
        match rm {
            Ok(rm) => match s
                .finish(rm)
                .await
                .and_then(|r| status_reply(r, "remove", &self.path))
            {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
                Err(e) => Err(e),
            },
            Err(e) => Err(e),
        }
    }

    fn bytes_written(&self) -> u64 {
        self.written
    }
}

impl SftpWriteHandle {
    /// Undo after the handle was closed by a failed `close`.
    async fn undo_closed(&mut self) -> Result<()> {
        match self.undo {
            Undo::Truncate(len) => {
                self.lease
                    .setstat(&self.path, FileAttributes::with_size(len))
                    .await
            }
            Undo::Remove => match self.lease.remove(&self.path).await {
                Err(e) if e.kind() != ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            },
        }
    }
}

impl Drop for SftpWriteHandle {
    fn drop(&mut self) {
        if self.state == WState::Open {
            // Not closed or aborted: release the server handle (data still
            // buffered here is lost, as with a crashed writer).
            self.inflight.clear();
            self.lease.close_nowait(self.handle.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use bytes::BytesMut;
    use tokio::sync::{mpsc, oneshot};

    use super::*;
    use crate::proto::{Reply, Status, Version, fxp, status};
    use crate::session::SessionOptions;
    use crate::session::testing::pair;

    /// Reads whole request packets from the client byte stream.
    async fn next_req(
        rx: &mut mpsc::UnboundedReceiver<Bytes>,
        buf: &mut BytesMut,
    ) -> Option<Bytes> {
        loop {
            if buf.len() >= 4 {
                let n = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
                if buf.len() >= 4 + n {
                    let mut p = buf.split_to(4 + n);
                    let _ = p.split_to(4);
                    return Some(p.freeze());
                }
            }
            buf.extend_from_slice(&rx.recv().await?);
        }
    }

    /// A write cancelled while it waits for window space must not lose the
    /// status of the WRITE it was waiting for: a failure of that WRITE has to
    /// surface on `close`.
    #[tokio::test]
    async fn cancelled_write_keeps_the_pending_write_status() {
        let (tx, rx, mut srx, stx) = pair();
        let (release_tx, release_rx) = oneshot::channel::<()>();
        let server = tokio::spawn(async move {
            let mut buf = BytesMut::new();
            let init = next_req(&mut srx, &mut buf).await.unwrap();
            assert_eq!(init[0], fxp::INIT);
            stx.send(
                Version {
                    version: 3,
                    extensions: vec![],
                }
                .encode(),
            )
            .unwrap();
            let mut release = Some(release_rx);
            while let Some(p) = next_req(&mut srx, &mut buf).await {
                let (id, r) = Request::decode(p).unwrap();
                let code = match r {
                    Request::Write { offset: 0, .. } => {
                        // Hold the first WRITE's reply until the client gave up
                        // waiting, then fail it.
                        if let Some(r) = release.take() {
                            let _ = r.await;
                        }
                        status::FAILURE
                    }
                    _ => status::OK,
                };
                stx.send(Reply::Status(Status::new(code)).encode(id))
                    .unwrap();
            }
        });
        let s = Session::start(tx, rx, SessionOptions::default(), "t".into(), None)
            .await
            .unwrap();
        let chunk = s.write_chunk();
        let mut w = SftpWriteHandle::new(
            Lease::new(s),
            Bytes::from_static(b"H"),
            "/f".into(),
            0,
            Undo::Remove,
            1,
            false,
            Arc::new(Stats::new()),
        );
        w.write(Bytes::from(vec![1u8; chunk])).await.unwrap();
        // The second write waits for the first WRITE's status (window of 1);
        // cancel it there.
        let r = tokio::time::timeout(
            Duration::from_millis(50),
            w.write(Bytes::from(vec![2u8; chunk])),
        )
        .await;
        assert!(r.is_err(), "the write should have been waiting");
        release_tx.send(()).unwrap();
        let e = w
            .close()
            .await
            .expect_err("close succeeded although a WRITE failed");
        assert_eq!(e.kind(), ErrorKind::Io);
        drop(w);
        server.abort();
    }

    /// A close cancelled after CLOSE was queued (while it waits for a WRITE
    /// status) must not make a later close() report success, and abort()
    /// must still undo the file.
    #[tokio::test]
    async fn cancelled_close_does_not_report_success_later() {
        let (tx, rx, mut srx, stx) = pair();
        let (release_tx, release_rx) = oneshot::channel::<()>();
        let (seen_tx, mut seen_rx) = mpsc::unbounded_channel::<&'static str>();
        let server = tokio::spawn(async move {
            let mut buf = BytesMut::new();
            next_req(&mut srx, &mut buf).await.unwrap();
            stx.send(
                Version {
                    version: 3,
                    extensions: vec![],
                }
                .encode(),
            )
            .unwrap();
            let mut release = Some(release_rx);
            while let Some(p) = next_req(&mut srx, &mut buf).await {
                let (id, r) = Request::decode(p).unwrap();
                let code = match r {
                    Request::Write { .. } => {
                        // Hold the WRITE reply until the client gave up on
                        // close, then fail it (ENOSPC-like).
                        if let Some(r) = release.take() {
                            let _ = r.await;
                        }
                        status::FAILURE
                    }
                    Request::Remove { .. } => {
                        let _ = seen_tx.send("remove");
                        status::OK
                    }
                    _ => status::OK,
                };
                stx.send(Reply::Status(Status::new(code)).encode(id))
                    .unwrap();
            }
        });
        let s = Session::start(tx, rx, SessionOptions::default(), "t".into(), None)
            .await
            .unwrap();
        let mut w = SftpWriteHandle::new(
            Lease::new(s),
            Bytes::from_static(b"H"),
            "/f".into(),
            0,
            Undo::Remove,
            4,
            false,
            Arc::new(Stats::new()),
        );
        w.write(Bytes::from_static(b"data")).await.unwrap();
        let r = tokio::time::timeout(Duration::from_millis(50), w.close()).await;
        assert!(r.is_err(), "close should have been waiting for the WRITE");
        release_tx.send(()).unwrap();
        let e = w
            .close()
            .await
            .expect_err("a re-close after a cancelled close reported success");
        assert_eq!(e.kind(), ErrorKind::Cancelled, "{e}");
        // abort() still undoes the partial file.
        w.abort().await.unwrap();
        assert_eq!(seen_rx.recv().await, Some("remove"));
        drop(w);
        server.abort();
    }

    /// A quirky server: answers each batch of READs in reverse order, returns
    /// short reads, over-long DATA and empty DATA mid-file and stops at a
    /// real length shorter than the size announced at open time (the file
    /// shrank). `read_at` must reassemble exactly the real bytes.
    async fn quirky_reads(real: usize, announced: u64, seed: u64, allow_empty: bool) {
        let content: Vec<u8> = (0..real as u32)
            .map(|i| (i.wrapping_mul(31) >> 3) as u8)
            .collect();
        let expect = content.clone();
        let (tx, rx, mut srx, stx) = pair();
        let server = tokio::spawn(async move {
            let mut buf = BytesMut::new();
            next_req(&mut srx, &mut buf).await.unwrap();
            stx.send(
                Version {
                    version: 3,
                    extensions: vec![],
                }
                .encode(),
            )
            .unwrap();
            let mut x = seed | 1;
            let mut rnd = move || {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x
            };
            loop {
                // Everything the client queued so far, answered backwards.
                let Some(first) = next_req(&mut srx, &mut buf).await else {
                    return;
                };
                let mut batch = vec![first];
                tokio::task::yield_now().await;
                while let Ok(c) = srx.try_recv() {
                    buf.extend_from_slice(&c);
                }
                while buf.len() >= 4 {
                    let n = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
                    if buf.len() < 4 + n {
                        break;
                    }
                    batch.push(next_req(&mut srx, &mut buf).await.unwrap());
                }
                for p in batch.into_iter().rev() {
                    let (id, r) = Request::decode(p).unwrap();
                    let reply = match r {
                        Request::Read { offset, len, .. } => {
                            let off = offset as usize;
                            if off >= content.len() {
                                Reply::Status(Status::new(status::EOF))
                            } else {
                                let avail = content.len() - off;
                                let pick = if allow_empty {
                                    rnd() % 5
                                } else {
                                    1 + rnd() % 4
                                };
                                let n = match pick {
                                    0 => 0,                         // empty DATA
                                    1 => (len as usize / 3).max(1), // short read
                                    2 => len as usize + 100,        // over-long
                                    _ => len as usize,
                                }
                                .min(avail);
                                if n == 0 && rnd() % 2 == 0 {
                                    // Empty DATA is legal but useless; keep
                                    // the transfer moving half of the time.
                                    Reply::Data(crate::proto::Payload::from_bytes(
                                        Bytes::copy_from_slice(
                                            &content[off..off + avail.min(len as usize)],
                                        ),
                                    ))
                                } else {
                                    Reply::Data(crate::proto::Payload::from_bytes(
                                        Bytes::copy_from_slice(&content[off..off + n]),
                                    ))
                                }
                            }
                        }
                        _ => Reply::Status(Status::new(status::OK)),
                    };
                    stx.send(reply.encode(id)).unwrap();
                }
            }
        });
        let s = Session::start(
            tx,
            rx,
            SessionOptions {
                read_chunk: Some(1024),
                ..Default::default()
            },
            "t".into(),
            None,
        )
        .await
        .unwrap();
        let info = FileInfo::file("/f", announced);
        let h = SftpReadHandle::new(
            Lease::new(s),
            Bytes::from_static(b"H"),
            info,
            16,
            Arc::new(Stats::new()),
        );
        let got = h.read_at(0, announced as usize).await.unwrap();
        // An empty DATA reply is treated as EOF at that offset, so the result
        // is a prefix of the real content; with no empty replies it is all.
        // Never more than the size at open time (the contract) or the real
        // content.
        let lim = real.min(announced as usize);
        assert!(got.len() <= lim);
        assert_eq!(&got[..], &expect[..got.len()], "seed {seed}");
        if !allow_empty {
            assert_eq!(got.len(), lim, "seed {seed}");
        }
        // Ranged reads in the middle agree with the content too; they are
        // not bounded by the size at open (reads go to the server's EOF).
        let mid = h.read_at(1500, 3000).await.unwrap();
        assert_eq!(
            &mid[..],
            &expect[1500.min(real)..(1500 + mid.len()).min(real)]
        );
        if !allow_empty {
            assert_eq!(
                mid.len(),
                3000.min(real.saturating_sub(1500)),
                "seed {seed}"
            );
        }
        // Reading to EOF ignores the size seen at open time: the whole real
        // content (it grew, shrank or reports size 0), as paramiko reads.
        let all = h.pipeline_to_eof(0, None).collect().await.unwrap();
        assert_eq!(&all[..], &expect[..all.len()], "seed {seed}");
        if !allow_empty {
            assert_eq!(all.len(), real, "seed {seed}");
            let tail = h.pipeline_to_eof(700, Some(5_000)).collect().await.unwrap();
            assert_eq!(
                &tail[..],
                &expect[700.min(real)..5_000.min(real)],
                "seed {seed}"
            );
        }
        drop(h);
        server.abort();
    }

    /// A well-behaved server holding `real` bytes that records `(offset,
    /// len)` of each READ it saw. It holds back its first reply until
    /// `together` READs arrived (or 2 s passed) and answers at once after
    /// that; the flag says whether `together` READs were there before the
    /// first reply, i.e. went out in the same round trip.
    async fn recorded_reads_to_eof_held(
        real: usize,
        announced: u64,
        chunk: usize,
        together: usize,
    ) -> (u32, Vec<(u64, u32)>, bool) {
        let content: Vec<u8> = (0..real as u32).map(|i| (i % 251) as u8).collect();
        let expect = content.clone();
        let (tx, rx, mut srx, stx) = pair();
        let (seen_tx, mut seen_rx) = mpsc::unbounded_channel::<(u64, u32)>();
        let (together_tx, together_rx) = oneshot::channel::<bool>();
        let server = tokio::spawn(async move {
            let mut buf = BytesMut::new();
            next_req(&mut srx, &mut buf).await.unwrap();
            stx.send(
                Version {
                    version: 3,
                    extensions: vec![],
                }
                .encode(),
            )
            .unwrap();
            let answer = |id: u32, r: Request| match r {
                Request::Read { offset, len, .. } => {
                    let off = offset as usize;
                    if off >= content.len() {
                        Reply::Status(Status::new(status::EOF)).encode(id)
                    } else {
                        let n = (len as usize).min(content.len() - off);
                        Reply::Data(crate::proto::Payload::from_bytes(Bytes::copy_from_slice(
                            &content[off..off + n],
                        )))
                        .encode(id)
                    }
                }
                _ => Reply::Status(Status::new(status::OK)).encode(id),
            };
            let record = |r: &Request| {
                if let Request::Read { offset, len, .. } = r {
                    let _ = seen_tx.send((*offset, *len));
                }
            };
            // Hold replies until `together` requests are in (or 2 s pass).
            let mut held: Vec<(u32, Request)> = Vec::new();
            while held.len() < together {
                let p = if held.is_empty() {
                    next_req(&mut srx, &mut buf).await
                } else {
                    tokio::time::timeout(Duration::from_secs(2), next_req(&mut srx, &mut buf))
                        .await
                        .unwrap_or(None)
                };
                let Some(p) = p else { break };
                let (id, r) = Request::decode(p).unwrap();
                record(&r);
                held.push((id, r));
            }
            let _ = together_tx.send(held.len() >= together);
            for (id, r) in held {
                let _ = stx.send(answer(id, r));
            }
            while let Some(p) = next_req(&mut srx, &mut buf).await {
                let (id, r) = Request::decode(p).unwrap();
                record(&r);
                let _ = stx.send(answer(id, r));
            }
        });
        let s = Session::start(
            tx,
            rx,
            SessionOptions {
                read_chunk: Some(chunk),
                ..Default::default()
            },
            "t".into(),
            None,
        )
        .await
        .unwrap();
        let chunk = s.read_chunk() as u32;
        let h = SftpReadHandle::new(
            Lease::new(s),
            Bytes::from_static(b"H"),
            FileInfo::file("/f", announced),
            16,
            Arc::new(Stats::new()),
        );
        let got = h.pipeline_to_eof(0, None).collect().await.unwrap();
        assert_eq!(&got[..], &expect[..], "real {real} announced {announced}");
        drop(h);
        server.abort();
        let together_ok = together_rx.await.unwrap_or(false);
        let mut seen = Vec::new();
        while let Ok(r) = seen_rx.try_recv() {
            seen.push(r);
        }
        (chunk, seen, together_ok)
    }

    /// [`recorded_reads_to_eof_held`] answering every READ at once.
    async fn recorded_reads_to_eof(
        real: usize,
        announced: u64,
        chunk: usize,
    ) -> (u32, Vec<(u64, u32)>) {
        let (c, seen, _) = recorded_reads_to_eof_held(real, announced, chunk, 1).await;
        (c, seen)
    }

    /// Reading a small file to EOF (`cat_file`) costs one round trip of
    /// READs: one READ of exactly the size seen at open plus the EOF probe
    /// right behind it, both sent together. Asking for a whole chunk first
    /// made the reply short, and the "fetch the rest" READ after it was a
    /// second round trip that only returned EOF.
    #[tokio::test]
    async fn small_file_to_eof_is_one_round_trip_of_reads() {
        // The server answers nothing before both READs are there: the probe
        // must not wait for the first reply.
        let (c, seen, together) = recorded_reads_to_eof_held(16 << 10, 16 << 10, 64 << 10, 2).await;
        assert!(c > 16 << 10, "the file must be smaller than a chunk");
        assert_eq!(seen, vec![(0, 16 << 10), (16 << 10, c)], "16 KiB file");
        assert!(together, "the EOF probe went out only after a reply");
        // Several chunks and a size that is not a multiple of the chunk:
        // whole chunks, the remainder up to the size, then the probe.
        let (c, seen) = recorded_reads_to_eof(100_000, 100_000, 8 << 10).await;
        let mut want: Vec<(u64, u32)> = (0..100_000u64 / u64::from(c))
            .map(|i| (i * u64::from(c), c))
            .collect();
        want.push((
            want.len() as u64 * u64::from(c),
            (100_000 % c as u64) as u32,
        ));
        want.push((100_000, c));
        assert_eq!(seen, want);
        // Size 0 at open: only the probe, which returns EOF.
        let (c, seen) = recorded_reads_to_eof(0, 0, 64 << 10).await;
        assert_eq!(seen, vec![(0, c)]);
        // Reads past the size seen at open still return everything: a file
        // that grew after open, and ones that report size 0 (/proc).
        recorded_reads_to_eof(200_000, 16 << 10, 64 << 10).await;
        recorded_reads_to_eof(70_000, 0, 64 << 10).await;
        recorded_reads_to_eof(5_000, 0, 64 << 10).await;
    }

    /// Concurrent `read_at` calls on one handle share its `max_inflight`
    /// READ budget: callers that fan a large read out into many `read_at`
    /// calls (fsfast-py's direct `cat_file` and guarded `cat_ranges` use the
    /// *filesystem's* batch concurrency, 64) must not multiply it. Without
    /// the shared budget 6 calls with `max_inflight=8` had 48 READs out.
    // On a paused clock (code review 2026-12-22, item C): the times are
    // the script's, not the machine's.
    #[tokio::test(start_paused = true)]
    async fn concurrent_read_at_calls_share_the_max_inflight_budget() {
        const SIZE: usize = 1 << 20;
        const MAX_INFLIGHT: usize = 8;
        let content: Vec<u8> = (0..SIZE as u32).map(|i| (i % 253) as u8).collect();
        let expect = content.clone();
        let (tx, rx, mut srx, stx) = pair();
        let (peak_tx, mut peak_rx) = mpsc::unbounded_channel::<usize>();
        let server = tokio::spawn(async move {
            let mut buf = BytesMut::new();
            next_req(&mut srx, &mut buf).await.unwrap();
            stx.send(
                Version {
                    version: 3,
                    extensions: vec![],
                }
                .encode(),
            )
            .unwrap();
            // Collect what arrives within 20 ms of the last request, then
            // answer all of it: the number held is what was outstanding.
            let mut held: Vec<(u32, Request)> = Vec::new();
            loop {
                let p = if held.is_empty() {
                    next_req(&mut srx, &mut buf).await
                } else {
                    match tokio::time::timeout(
                        Duration::from_millis(20),
                        next_req(&mut srx, &mut buf),
                    )
                    .await
                    {
                        Ok(p) => p,
                        Err(_) => {
                            let _ = peak_tx.send(held.len());
                            for (id, r) in held.drain(..) {
                                let reply = match r {
                                    Request::Read { offset, len, .. } => {
                                        let off = offset as usize;
                                        if off >= content.len() {
                                            Reply::Status(Status::new(status::EOF))
                                        } else {
                                            let n = (len as usize).min(content.len() - off);
                                            Reply::Data(crate::proto::Payload::from_bytes(
                                                Bytes::copy_from_slice(&content[off..off + n]),
                                            ))
                                        }
                                    }
                                    _ => Reply::Status(Status::new(status::OK)),
                                };
                                let _ = stx.send(reply.encode(id));
                            }
                            continue;
                        }
                    }
                };
                let Some(p) = p else { return };
                held.push(Request::decode(p).unwrap());
            }
        });
        let s = Session::start(
            tx,
            rx,
            SessionOptions {
                read_chunk: Some(8 << 10),
                ..Default::default()
            },
            "t".into(),
            None,
        )
        .await
        .unwrap();
        let h = Arc::new(SftpReadHandle::new(
            Lease::new(s),
            Bytes::from_static(b"H"),
            FileInfo::file("/f", SIZE as u64),
            MAX_INFLIGHT,
            Arc::new(Stats::new()),
        ));
        let part = SIZE / 6 + 1;
        let calls: Vec<_> = (0..6)
            .map(|i| {
                let h = h.clone();
                tokio::spawn(async move { (i, h.read_at((i * part) as u64, part).await) })
            })
            .collect();
        for c in calls {
            let (i, r) = c.await.unwrap();
            let off = i * part;
            let end = (off + part).min(SIZE);
            assert_eq!(&r.unwrap()[..], &expect[off..end], "call {i}");
        }
        server.abort();
        let mut peak = 0;
        while let Ok(n) = peak_rx.try_recv() {
            peak = peak.max(n);
        }
        assert!(
            peak <= MAX_INFLIGHT,
            "{peak} READs were outstanding at once, max_inflight is {MAX_INFLIGHT}"
        );
        assert!(peak >= 2, "the reads were not pipelined at all: {peak}");
    }

    // spec: OPENSSH-PROTOCOL:4.8:11
    // OpenSSH PROTOCOL, 4.8: a server may answer a READ with fewer bytes than
    // asked; the rest of the range is asked for again.
    #[tokio::test]
    async fn out_of_order_short_and_overlong_reads_reassemble() {
        for seed in 1..40 {
            quirky_reads(10_000 + seed as usize * 37, 20_000, seed, seed % 2 == 0).await;
            // File exactly as announced, and a file read past its end.
            quirky_reads(9_000, 9_000, seed, false).await;
            quirky_reads(1_200, 1_000, seed, false).await;
            // A file that grew a lot since open, and one that reports size 0
            // (/proc): reading to EOF still returns all of it.
            quirky_reads(50_000, 1_000, seed, false).await;
            quirky_reads(3_000, 0, seed, false).await;
            quirky_reads(0, 0, seed, false).await;
        }
    }

    /// A scripted server: answers the INIT, then every request in its own
    /// task after `delay(index, request)` (index counts requests after
    /// INIT). READs return `content`, STATs a 5-byte file, the rest OK.
    fn delayed_server(
        mut srx: mpsc::UnboundedReceiver<Bytes>,
        stx: mpsc::UnboundedSender<Bytes>,
        content: Bytes,
        delay: impl Fn(usize, &Request) -> Duration + Send + 'static,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            let mut buf = BytesMut::new();
            next_req(&mut srx, &mut buf).await.unwrap();
            stx.send(
                Version {
                    version: 3,
                    extensions: vec![],
                }
                .encode(),
            )
            .unwrap();
            let mut n = 0;
            while let Some(p) = next_req(&mut srx, &mut buf).await {
                let (id, r) = Request::decode(p).unwrap();
                let d = delay(n, &r);
                n += 1;
                let reply = match r {
                    Request::Read { offset, len, .. } => {
                        let off = offset as usize;
                        if off >= content.len() {
                            Reply::Status(Status::new(status::EOF))
                        } else {
                            let end = (off + len as usize).min(content.len());
                            Reply::Data(crate::proto::Payload::from_bytes(content.slice(off..end)))
                        }
                    }
                    Request::Stat { .. } => Reply::Attrs(crate::proto::FileAttributes {
                        size: Some(5),
                        ..Default::default()
                    }),
                    _ => Reply::Status(Status::new(status::OK)),
                };
                let stx = stx.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(d).await;
                    let _ = stx.send(reply.encode(id));
                });
            }
        })
    }

    /// The TTFB of a request runs from sending it to its reply's arrival at
    /// the session's reader task: neither the time before the send (here
    /// 200 ms) nor a caller that collects the reply late (400 ms after
    /// sending, the reply came after 100 ms) counts.
    // On a paused clock (code review 2026-12-22, item C): the times are
    // the script's, not the machine's.
    #[tokio::test(start_paused = true)]
    async fn request_ttfb_runs_from_send_to_the_replys_arrival() {
        let (tx, rx, srx, stx) = pair();
        let server = delayed_server(srx, stx, Bytes::new(), |_, _| Duration::from_millis(100));
        let s = Session::start(tx, rx, SessionOptions::default(), "t".into(), None)
            .await
            .unwrap();
        let (r, ttfb) = crate::ttfb::scope(async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            let c = s
                .start_call(&Request::Stat {
                    path: Bytes::from_static(b"/f"),
                })
                .unwrap();
            tokio::time::sleep(Duration::from_millis(400)).await;
            s.finish(c).await
        })
        .await;
        r.unwrap();
        let t = ttfb.expect("no TTFB recorded");
        assert!(
            (Duration::from_millis(100)..Duration::from_millis(250)).contains(&t),
            "TTFB {t:?}, expected the server's 100 ms"
        );
        server.abort();
    }

    /// A reply that spans several channel chunks keeps its first chunk's
    /// arrival time (the reader task's `frame_start`): the server sends the
    /// first half of a DATA reply after 100 ms and the rest 300 ms later, so
    /// the TTFB is ~100 ms, not the ~400 ms at which the frame completes.
    // On a paused clock (code review 2026-12-22, item C): the times are
    // the script's, not the machine's.
    #[tokio::test(start_paused = true)]
    async fn multi_chunk_reply_ttfb_is_its_first_chunks() {
        let (tx, rx, mut srx, stx) = pair();
        let server = tokio::spawn(async move {
            let mut buf = BytesMut::new();
            next_req(&mut srx, &mut buf).await.unwrap();
            stx.send(
                Version {
                    version: 3,
                    extensions: vec![],
                }
                .encode(),
            )
            .unwrap();
            let p = next_req(&mut srx, &mut buf).await.unwrap();
            let (id, _) = Request::decode(p).unwrap();
            let reply = Reply::Data(crate::proto::Payload::from_bytes(Bytes::from(vec![
                7u8;
                4096
            ])))
            .encode(id);
            let mid = reply.len() / 2;
            tokio::time::sleep(Duration::from_millis(100)).await;
            stx.send(reply.slice(..mid)).unwrap();
            tokio::time::sleep(Duration::from_millis(300)).await;
            stx.send(reply.slice(mid..)).unwrap();
            // Keep the channel open until the test ends.
            while next_req(&mut srx, &mut buf).await.is_some() {}
        });
        let s = Session::start(tx, rx, SessionOptions::default(), "t".into(), None)
            .await
            .unwrap();
        let (r, ttfb) = crate::ttfb::scope(async {
            let c = s
                .start_call(&Request::Read {
                    handle: Bytes::from_static(b"H"),
                    offset: 0,
                    len: 4096,
                })
                .unwrap();
            s.finish(c).await
        })
        .await;
        r.unwrap();
        let t = ttfb.expect("no TTFB recorded");
        assert!(
            (Duration::from_millis(100)..Duration::from_millis(300)).contains(&t),
            "TTFB {t:?}, expected the first chunk's 100 ms (whole frame: 400 ms)"
        );
        server.abort();
    }

    /// Like F-a0-018 for SMB: WRITE statuses are reaped lazily, so a WRITE's
    /// TTFB must come from when its reply arrived, not from the reap (the
    /// server answers after 300 ms; the handle reaps 500 ms after sending).
    // On a paused clock (code review 2026-12-22, item C): the times are
    // the script's, not the machine's.
    #[tokio::test(start_paused = true)]
    async fn write_ttfb_is_measured_from_sending_the_write() {
        let (tx, rx, srx, stx) = pair();
        let server = delayed_server(srx, stx, Bytes::new(), |_, r| match r {
            Request::Write { .. } => Duration::from_millis(300),
            _ => Duration::ZERO,
        });
        let s = Session::start(tx, rx, SessionOptions::default(), "t".into(), None)
            .await
            .unwrap();
        let stats = Arc::new(Stats::new());
        let mut w = SftpWriteHandle::new(
            Lease::new(s.clone()),
            Bytes::from_static(b"H"),
            "/f".into(),
            0,
            Undo::Remove,
            4,
            false,
            stats.clone(),
        );
        w.write(Bytes::from(vec![1u8; s.write_chunk()]))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(500)).await;
        w.close().await.unwrap();
        let snap = stats.snapshot();
        let t = snap.ttfb(OpKind::Write);
        assert_eq!(t.count, 1, "{snap:?}");
        assert!(
            (300_000..450_000).contains(&t.min_us),
            "WRITE TTFB {} us, expected the server's 300 ms",
            t.min_us
        );
        server.abort();
    }

    /// A pipelined `read_at` records the TTFB of its first READ reply, not
    /// the whole pipeline: the first READ is answered after 150 ms, the
    /// others after 450 ms.
    // On a paused clock (code review 2026-12-22, item C): the times are
    // the script's, not the machine's.
    #[tokio::test(start_paused = true)]
    async fn read_at_ttfb_is_its_first_replys() {
        let content = Bytes::from((0..64u32 << 10).map(|i| i as u8).collect::<Vec<_>>());
        let (tx, rx, srx, stx) = pair();
        let server = delayed_server(srx, stx, content.clone(), |i, _| {
            Duration::from_millis(if i == 0 { 150 } else { 450 })
        });
        let s = Session::start(
            tx,
            rx,
            SessionOptions {
                read_chunk: Some(8 << 10),
                ..Default::default()
            },
            "t".into(),
            None,
        )
        .await
        .unwrap();
        let stats = Arc::new(Stats::new());
        let h = SftpReadHandle::new(
            Lease::new(s),
            Bytes::from_static(b"H"),
            FileInfo::file("/f", content.len() as u64),
            16,
            stats.clone(),
        );
        assert_eq!(h.read_at(0, content.len()).await.unwrap(), content);
        let snap = stats.snapshot();
        let t = snap.ttfb(OpKind::Read);
        let l = snap.latency(OpKind::Read);
        assert_eq!(t.count, 1, "{snap:?}");
        assert!(
            (150_000..300_000).contains(&t.min_us),
            "read_at TTFB {} us, expected the first READ's 150 ms",
            t.min_us
        );
        assert!(l.min_us >= 450_000, "latency {} us", l.min_us);
        server.abort();
    }

    /// `read_at_into` returns the bytes `read_at` returns: pipelined
    /// reads, a read ending at EOF, one past it, and a destination larger
    /// than the file.
    // spec: none
    // The read contract of fsfast-core (`ReadHandle::read_at_into`).
    #[tokio::test]
    async fn read_at_into_fills_the_destination_like_read_at() {
        let content = Bytes::from((0..64u32 << 10).map(|i| (i * 7) as u8).collect::<Vec<_>>());
        let (tx, rx, srx, stx) = pair();
        let server = delayed_server(srx, stx, content.clone(), |_, _| Duration::ZERO);
        let s = Session::start(
            tx,
            rx,
            SessionOptions {
                read_chunk: Some(8 << 10),
                ..Default::default()
            },
            "t".into(),
            None,
        )
        .await
        .unwrap();
        let stats = Arc::new(Stats::new());
        let h = SftpReadHandle::new(
            Lease::new(s),
            Bytes::from_static(b"H"),
            FileInfo::file("/f", content.len() as u64),
            16,
            stats.clone(),
        );
        assert!(h.fills_caller_buffers());
        let n = content.len();
        for (off, len) in [
            (0usize, 10usize),
            (5, 8 << 10),
            (100, (20 << 10) + 1),
            (0, n),
            (0, n + 500),
            (n - 3, 100),
            (n, 10),
            (7, 0),
        ] {
            let want = h.read_at(off as u64, len).await.unwrap();
            let before = stats.snapshot().bytes_read;
            let mut dst = vec![0xEEu8; len];
            let got = h.read_at_into(off as u64, &mut dst).await.unwrap();
            assert_eq!(got, want.len(), "offset {off} len {len}");
            assert_eq!(&dst[..got], &want[..], "offset {off} len {len}");
            assert!(
                dst[got..].iter().all(|b| *b == 0xEE),
                "offset {off} len {len}"
            );
            assert_eq!(
                stats.snapshot().bytes_read - before,
                got as u64,
                "offset {off} len {len}"
            );
        }
        server.abort();
    }
}
