//! The read (idle) timeout: how long a request may go without progress.
//!
//! reqwest's own `read_timeout` is a fixed deadline from sending a request
//! to receiving the response head. An upload that takes longer than that to
//! transmit is cut off however steadily it progresses (a multi-GiB
//! `put_file`, an `open_write` stream fed over minutes). fsfast therefore
//! enforces the timeout itself:
//!
//! * While the request is in flight, every request-body chunk handed to
//!   hyper marks [`Activity`]; the wait for the response head fails only
//!   after `read_timeout` without any (see [`until_idle`]). Stream bodies
//!   (files, chunk lists, streams, and in-memory buffers too large to keep
//!   resendable) are fed in [`SLICE`]-sized pieces (zero-copy
//!   [`Bytes::slice`]s) so progress stays visible. While hyper waits for the *caller* to produce the next
//!   body chunk (a streaming upload fed by a slow computation), the clock is
//!   stopped: only waits on the server count.
//! * Once the whole body has been handed over, its tail may still sit in
//!   hyper's write queue and the kernel's socket send buffer (up to
//!   `net.ipv4.tcp_wmem`'s 4 MiB), draining at the connection's share of the
//!   link with no further progress visible here. The idle clock therefore
//!   starts that much later: by the time it took to hand over the last
//!   [`TAIL`] bytes, which in steady state (handover paced by the drain) is
//!   about how long the buffered tail needs. See [`Tracked`].
//! * In-memory bodies sent as one reusable buffer (redirect-following
//!   clients only, see `request::REUSABLE_BYTES_MAX`) report no progress at
//!   all; their idle clock starts after an allowance for their size
//!   ([`Activity::defer`]).
//! * Response-body reads time out when no chunk arrives for `read_timeout`
//!   ([`crate::Response`], [`crate::BodyStream`]).

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use fsfast_core::Error;
use futures::{Stream, StreamExt};
use tokio::time::Instant;

/// Request-body chunks larger than this are handed to hyper in slices, so
/// upload progress is observed at least this often. hyper polls the body
/// again only once it has written out the chunk it holds, so the slice
/// size bounds the slowest per-connection rate that still counts as
/// progress: `SLICE / read_timeout`, ~4 KiB/s at the 15 s default (with
/// 1 MiB it was ~70 KiB/s, which 32 concurrent uploads on a 10 Mbit/s link
/// fall below). Slicing is zero-copy, so a smaller slice costs only a few
/// more polls.
pub(crate) const SLICE: usize = 64 << 10;

/// An upper estimate of the body bytes that can still be buffered between
/// hyper's body poll and the wire after the last one was handed over:
/// Linux's default maximum socket send buffer (`net.ipv4.tcp_wmem`, 4 MiB)
/// plus hyper's write queue (up to a [`SLICE`] and its own ~400 KiB).
/// Overestimating only delays the detection of a server that has received
/// the body but never answers; underestimating cuts off slow uploads.
pub(crate) const TAIL: u64 = 6 << 20;

/// When a request last made progress (shared with its body stream).
#[derive(Debug, Clone)]
pub(crate) struct Activity {
    base: Instant,
    /// Nanoseconds since `base` of the last progress.
    last: Arc<AtomicU64>,
    /// hyper is waiting for the request body's producer, not for the server.
    producer_wait: Arc<AtomicBool>,
}

impl Activity {
    /// Activity starting now.
    pub(crate) fn new() -> Self {
        Activity {
            base: Instant::now(),
            last: Arc::new(AtomicU64::new(0)),
            producer_wait: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Record progress now.
    pub(crate) fn touch(&self) {
        let nanos = u64::try_from(self.base.elapsed().as_nanos()).unwrap_or(u64::MAX);
        self.last.fetch_max(nanos, Ordering::Relaxed);
    }

    /// Count `d` from now as progress: the idle clock starts only after it.
    /// Later touches cannot shorten it.
    pub(crate) fn defer(&self, d: Duration) {
        let nanos = u64::try_from((self.base.elapsed() + d).as_nanos()).unwrap_or(u64::MAX);
        self.last.fetch_max(nanos, Ordering::Relaxed);
    }

    fn waiting_for_producer(&self) -> bool {
        self.producer_wait.load(Ordering::Relaxed)
    }

    fn last(&self) -> Instant {
        self.base + Duration::from_nanos(self.last.load(Ordering::Relaxed))
    }
}

/// A request body stream that records progress in an [`Activity`]: every
/// item (and the end) counts as progress, and a pending poll means hyper is
/// waiting for the producer, which stops the idle clock.
///
/// When the last byte has been handed over (`len` reached, or the end of a
/// stream of unknown length), the idle clock is deferred by the time it took
/// to hand over the final [`TAIL`] bytes: hyper takes the next chunk only
/// once the previous ones have drained far enough, so that time estimates
/// how long the bytes still buffered below hyper need to reach the server.
/// (A body shorter than what the buffers hold is absorbed at once and gets
/// next to no allowance; botocore's `read_timeout` likewise starts once the
/// last byte is in the kernel.)
pub(crate) struct Tracked<S> {
    inner: S,
    activity: Activity,
    /// The body's length, when known (hyper stops polling once it is sent).
    len: Option<u64>,
    sent: u64,
    /// `(when, bytes handed over by then)`, oldest first: the newest sample
    /// at least [`TAIL`] bytes behind `sent`, and every one after it.
    history: VecDeque<(Instant, u64)>,
    done: bool,
}

impl<S> Tracked<S> {
    pub(crate) fn new(inner: S, activity: Activity, len: Option<u64>) -> Self {
        Tracked {
            inner,
            activity,
            len,
            sent: 0,
            history: VecDeque::new(),
            done: false,
        }
    }

    /// Record that `n` more bytes were handed over at `now`.
    fn handed_over(&mut self, n: u64, now: Instant) {
        if self.history.is_empty() {
            // The first poll: handover starts now, not when the body was
            // built (connecting does not count).
            self.history.push_back((now, 0));
        }
        self.sent += n;
        self.history.push_back((now, self.sent));
        let behind = self.sent.saturating_sub(TAIL);
        while self.history.len() > 1 && self.history[1].1 <= behind {
            self.history.pop_front();
        }
    }

    /// How long handing over the last [`TAIL`] bytes took (the time since
    /// the last moment at least that much was still to go).
    fn tail_time(&self, now: Instant) -> Duration {
        self.history
            .front()
            .map_or(Duration::ZERO, |&(t, _)| now.saturating_duration_since(t))
    }

    fn finish(&mut self, now: Instant) {
        if !self.done {
            self.done = true;
            self.activity.defer(self.tail_time(now));
        }
    }
}

impl<S, E> Stream for Tracked<S>
where
    S: Stream<Item = Result<Bytes, E>> + Unpin,
{
    type Item = S::Item;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<S::Item>> {
        let polled = self.inner.poll_next_unpin(cx);
        let waiting = polled.is_pending();
        if !waiting {
            self.activity.touch();
            let now = Instant::now();
            match &polled {
                Poll::Ready(Some(Ok(b))) => {
                    let n = b.len() as u64;
                    self.handed_over(n, now);
                    if self.len.is_some_and(|len| self.sent >= len) {
                        self.finish(now);
                    }
                }
                Poll::Ready(None) => self.finish(now),
                _ => {}
            }
        }
        self.activity
            .producer_wait
            .store(waiting, Ordering::Relaxed);
        polled
    }
}

/// `b` as pieces of at most [`SLICE`] bytes (no copies).
pub(crate) fn slices(b: Bytes) -> impl Iterator<Item = Bytes> {
    let len = b.len();
    (0..len.div_ceil(SLICE).max(1)).map(move |i| b.slice(i * SLICE..((i + 1) * SLICE).min(len)))
}

/// Run `fut` (sending a request and waiting for its response head) until it
/// completes, or until `idle` passes without `activity`. `None` for `idle`
/// waits indefinitely.
pub(crate) async fn until_idle<F: Future>(
    fut: F,
    idle: Option<Duration>,
    activity: &Activity,
) -> Result<F::Output, Elapsed> {
    let Some(idle) = idle else {
        return Ok(fut.await);
    };
    tokio::pin!(fut);
    loop {
        let deadline = activity.last() + idle;
        tokio::select! {
            biased;
            out = &mut fut => return Ok(out),
            () = tokio::time::sleep_until(deadline) => {
                if activity.waiting_for_producer() {
                    // The caller, not the server, is slow: restart the clock.
                    activity.touch();
                } else if activity.last() + idle <= Instant::now() {
                    // (Otherwise the body progressed while we slept.)
                    return Err(Elapsed(idle));
                }
            }
        }
    }
}

/// No progress for the read timeout.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Elapsed(pub(crate) Duration);

impl Elapsed {
    /// The fsfast error (`Timeout`, retryable like any timeout).
    pub(crate) fn into_error(self, what: &str, path: &str) -> Error {
        Error::timeout(format!(
            "{what}: no progress for {:?} (read_timeout)",
            self.0
        ))
        .with_path(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    #[test]
    fn slices_cover_the_buffer_without_copies() {
        let b = Bytes::from(vec![5u8; 2 * SLICE + 3]);
        let parts: Vec<Bytes> = slices(b.clone()).collect();
        assert_eq!(
            parts.iter().map(Bytes::len).collect::<Vec<_>>(),
            [SLICE, SLICE, 3]
        );
        assert_eq!(parts[1].as_ptr(), b[SLICE..].as_ptr());
        assert_eq!(slices(Bytes::new()).count(), 1);
    }

    const MIB: usize = 1 << 20;

    /// Uploads sharing a slow link (32 x 4 MiB on 10 Mbit/s: ~39 KB/s
    /// each, socket buffers of a few KiB) are seen progressing once per
    /// slice: a slice must drain within `read_timeout` even at a few KiB/s.
    /// (Loopback cannot model this: its socket buffers grow to MiBs.)
    #[tokio::test(start_paused = true)]
    async fn every_slice_of_a_body_marks_progress_at_slow_per_stream_rates() {
        const { assert!(SLICE <= 64 << 10) };
        let body = Bytes::from(vec![1u8; 4 << 20]);
        let a = Activity::new();
        let len = body.len() as u64;
        let pieces = futures::stream::iter(slices(body).map(Ok::<_, io::Error>));
        let mut t = Tracked::new(pieces, a.clone(), Some(len));
        // 39 KB/s: each slice takes ~1.7 s to drain, well within the 15 s
        // default (a 1 MiB slice took 27 s).
        let per_slice = Duration::from_secs_f64(SLICE as f64 / 39_000.0);
        assert!(per_slice < Duration::from_secs(15) / 4, "{per_slice:?}");
        let mut n = 0;
        while let Some(p) = t.next().await {
            assert!(p.unwrap().len() <= SLICE);
            n += 1;
            if (n as u64) * (SLICE as u64) < len {
                assert_eq!(a.last(), Instant::now(), "slice {n} marked no progress");
            }
            tokio::time::sleep(per_slice).await;
        }
        assert_eq!(n, (4 << 20) / SLICE);
    }

    /// Hand over `chunks` MiB, one per `every`, through a [`Tracked`]
    /// stream of known (or unknown) length; returns the activity.
    async fn hand_over(chunks: u64, every: Duration, known_len: bool) -> Activity {
        let a = Activity::new();
        let items = (0..chunks).map(|_| Ok::<_, io::Error>(Bytes::from(vec![0u8; MIB])));
        let len = known_len.then_some(chunks * MIB as u64);
        let mut t = Tracked::new(futures::stream::iter(items), a.clone(), len);
        let mut n = 0;
        while n < chunks {
            tokio::time::sleep(every).await;
            t.next().await.unwrap().unwrap();
            n += 1;
        }
        if !known_len {
            assert!(t.next().await.is_none());
        }
        a
    }

    #[tokio::test(start_paused = true)]
    async fn the_idle_clock_waits_for_the_buffered_tail_to_drain() {
        let mib = TAIL / MIB as u64;
        for known_len in [true, false] {
            // 16 MiB, one MiB per 100 ms: the last TAIL bytes took
            // `mib` * 100 ms to hand over, so the clock starts that late.
            let a = hand_over(16, Duration::from_millis(100), known_len).await;
            let deferred = a.last() - Instant::now();
            assert_eq!(
                deferred,
                Duration::from_millis(100) * mib as u32,
                "{known_len}"
            );
            // A body the buffers absorb at once gets no allowance.
            let a = hand_over(2, Duration::ZERO, known_len).await;
            assert_eq!(a.last(), Instant::now());
        }
        // A short body that trickles out gets the time from its first
        // handover to its last.
        let a = hand_over(3, Duration::from_millis(300), true).await;
        assert_eq!(a.last() - Instant::now(), Duration::from_millis(600));
        // Deferral never moves the clock back.
        let a = Activity::new();
        a.defer(Duration::from_secs(5));
        a.touch();
        a.defer(Duration::from_secs(1));
        assert_eq!(a.last() - Instant::now(), Duration::from_secs(5));
    }

    #[tokio::test(start_paused = true)]
    async fn idle_deadline_moves_with_activity() {
        let a = Activity::new();
        let toucher = {
            let a = a.clone();
            async move {
                for _ in 0..10 {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    a.touch();
                }
                tokio::time::sleep(Duration::from_secs(10)).await;
            }
        };
        let start = Instant::now();
        let r = until_idle(toucher, Some(Duration::from_millis(100)), &a).await;
        assert!(r.is_err());
        // 500 ms of activity, then 100 ms idle.
        let took = start.elapsed();
        assert!(
            took >= Duration::from_millis(600) && took < Duration::from_millis(700),
            "{took:?}"
        );
        assert_eq!(
            until_idle(async { 7 }, Some(Duration::ZERO), &Activity::new())
                .await
                .unwrap(),
            7
        );
        assert_eq!(until_idle(async { 8 }, None, &a).await.unwrap(), 8);
    }
}
