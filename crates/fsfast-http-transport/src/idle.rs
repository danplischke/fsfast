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
//! * Known limit (F-a0-017 residual): progress is seen only when hyper
//!   takes a chunk, and hyper comes back only once the socket is writable
//!   again, which Linux signals after about a third of the (autotuned) send
//!   buffer has drained, whatever [`SLICE`] is. A steady upload that drains
//!   less than ~1.1-1.5 MB per `read_timeout` therefore looks idle: measured
//!   on loopback with a 1 s timeout, a reader at ~1.1 MB/s was cut off and
//!   one at ~1.5 MB/s was not (256 KiB and 64 KiB slices made no
//!   difference). At the default 15 s that is a floor of roughly
//!   75-100 KB/s per stream (16 streams on an uplink below ~10-13 Mbit/s).
//!   s3fs/aiohttp has no such floor (it does not time body writes). Seeing
//!   the socket's own drain (`TCP_INFO`) would remove it; reqwest does not
//!   expose the socket. Measured again with our own client (plan 7.10,
//!   2026-12-25, loopback on a shared 4-core Linux machine, 1 s timeout,
//!   64 MiB body, one run per rate): a reader at 0.1, 0.3, 0.6, 0.9 and
//!   1.1 MB/s was cut off, at 1.5 and 2.5 MB/s not (watched for 25 s). The
//!   floor is unchanged: it comes from when the socket becomes writable.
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
/// upload progress is observed at least this often. hyper buffers a few
/// hundred KiB before it polls the body again, so this tracks the socket.
pub(crate) const SLICE: usize = 1 << 20;

/// An upper estimate of the body bytes that can still be buffered between
/// hyper's body poll and the wire after the last one was handed over:
/// Linux's default maximum socket send buffer (`net.ipv4.tcp_wmem`, 4 MiB)
/// plus hyper's write queue (up to a [`SLICE`] and its own ~400 KiB).
/// Overestimating only delays the detection of a server that has received
/// the body but never answers; underestimating cuts off slow uploads.
pub(crate) const TAIL: u64 = 6 << 20;

/// How many idle periods (`read_timeout`s) of producer-paced time a
/// [`Tracked`] body may count towards its tail allowance. Two keep every
/// case the wall-clock rule (19900b0) passed in the F-a0-017 review (a
/// producer up to ~1.5x faster than a slow link, 6 MiB body); it bounds how
/// much a slow producer delays detecting a server that never answers to
/// that many timeouts.
const PRODUCER_CREDIT_IDLE_PERIODS: u32 = 2;

/// When a request last made progress (shared with its body stream).
#[derive(Debug, Clone)]
pub(crate) struct Activity {
    base: Instant,
    /// Nanoseconds since `base` of the last progress.
    last: Arc<AtomicU64>,
    /// hyper is waiting for the request body's producer, not for the server.
    producer_wait: Arc<AtomicBool>,
    /// hyper has asked a [`Tracked`] body for data at least once.
    body_polled: Arc<AtomicBool>,
    /// How much producer-paced time a [`Tracked`] body may count towards
    /// its tail allowance (see there); zero unless set.
    producer_credit: Duration,
}

impl Activity {
    /// Activity starting now.
    pub(crate) fn new() -> Self {
        Activity {
            base: Instant::now(),
            last: Arc::new(AtomicU64::new(0)),
            producer_wait: Arc::new(AtomicBool::new(false)),
            body_polled: Arc::new(AtomicBool::new(false)),
            producer_credit: Duration::ZERO,
        }
    }

    /// Activity starting now, for a request with idle timeout `idle`: a
    /// tracked body may count producer-paced time up to
    /// [`PRODUCER_CREDIT_IDLE_PERIODS`] idle periods towards its tail
    /// allowance.
    pub(crate) fn for_idle_timeout(idle: Option<Duration>) -> Self {
        Activity {
            producer_credit: idle.map_or(Duration::ZERO, |d| d * PRODUCER_CREDIT_IDLE_PERIODS),
            ..Activity::new()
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

    /// Whether hyper has asked a [`Tracked`] body for data: if not once
    /// before the response came, the request went out without it.
    pub(crate) fn body_was_polled(&self) -> bool {
        self.body_polled.load(Ordering::Relaxed)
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
///
/// *Drain-paced* time counts in full: from handing a chunk to hyper until
/// hyper polls for the next one. Time hyper then spends waiting for the
/// producer (a pending poll) is ambiguous. With a producer slower than the
/// link it drains nothing (the buffers are empty), and counting it would
/// stretch the allowance to however long the producer took to make the last
/// [`TAIL`] bytes (hours, for a slow `open_write`), leaving a server that
/// never answers undetected that long. With a producer a little faster than
/// a slow link, though, the kernel's send buffer absorbs the backlog, hyper
/// never waits on the socket, and that backlog drains exactly while hyper
/// waits for the producer; leaving it out cuts such uploads off. The
/// allowance is therefore the wall-clock tail time, but at most the
/// drain-paced tail time plus the activity's producer credit (two
/// `read_timeout`s for a client request, see
/// [`Activity::for_idle_timeout`]).
///
/// Each drain-paced gap is itself bounded by the idle timeout, so the
/// allowance is at most (chunks in the tail + 2) x `read_timeout`: about
/// 8x for 1 MiB slices, more for a stream of small chunks (up to ~98x for
/// 64 KiB chunks), which bounds how late a server that takes the whole body
/// and never answers is detected.
pub(crate) struct Tracked<S> {
    inner: S,
    activity: Activity,
    /// The body's length, when known (hyper stops polling once it is sent).
    len: Option<u64>,
    sent: u64,
    /// Drain-paced time so far (see above).
    paced: Duration,
    /// When the last chunk was handed over, until hyper polls again.
    handed_at: Option<Instant>,
    /// `(paced time, handover time, bytes handed over by then)`, oldest
    /// first: the newest sample at least [`TAIL`] bytes behind `sent`, and
    /// every one after it. The first entry's time is hyper's first poll.
    history: VecDeque<(Duration, Instant, u64)>,
    /// The latest handover.
    last_handover: Instant,
    done: bool,
}

impl<S> Tracked<S> {
    pub(crate) fn new(inner: S, activity: Activity, len: Option<u64>) -> Self {
        Tracked {
            inner,
            activity,
            len,
            sent: 0,
            paced: Duration::ZERO,
            handed_at: None,
            history: VecDeque::from([(Duration::ZERO, Instant::now(), 0)]),
            last_handover: Instant::now(),
            done: false,
        }
    }

    /// hyper polls for more at `now`: the time since the previous handover
    /// was spent draining it.
    fn polled(&mut self, now: Instant) {
        if self.sent == 0 && !self.done {
            // Nothing handed over yet: the tail's wall clock starts at the
            // latest poll (not at connection setup).
            if let Some(front) = self.history.front_mut() {
                front.1 = now;
            }
        }
        if let Some(t) = self.handed_at.take() {
            self.paced += now.saturating_duration_since(t);
        }
    }

    /// Record that `n` more bytes were handed over at `now`.
    fn handed_over(&mut self, n: u64, now: Instant) {
        self.handed_at = Some(now);
        self.last_handover = now;
        self.sent += n;
        self.history.push_back((self.paced, now, self.sent));
        let behind = self.sent.saturating_sub(TAIL);
        while self.history.len() > 1 && self.history[1].2 <= behind {
            self.history.pop_front();
        }
    }

    /// How long handing over the last [`TAIL`] bytes took (since the last
    /// moment at least that much was still to go): wall-clock time, but at
    /// most the drain-paced time plus the producer credit (see above).
    fn tail_time(&self) -> Duration {
        self.history
            .front()
            .map_or(Duration::ZERO, |&(paced, at, _)| {
                let wall = self.last_handover.saturating_duration_since(at);
                let paced = self.paced.saturating_sub(paced);
                wall.min(paced + self.activity.producer_credit)
            })
    }

    fn finish(&mut self) {
        if !self.done {
            self.done = true;
            self.activity.defer(self.tail_time());
        }
    }
}

impl<S, E> Stream for Tracked<S>
where
    S: Stream<Item = Result<Bytes, E>> + Unpin,
{
    type Item = S::Item;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<S::Item>> {
        self.activity.body_polled.store(true, Ordering::Relaxed);
        self.polled(Instant::now());
        let polled = self.inner.poll_next_unpin(cx);
        let waiting = polled.is_pending();
        if !waiting {
            self.activity.touch();
            match &polled {
                Poll::Ready(Some(Ok(b))) => {
                    let n = b.len() as u64;
                    self.handed_over(n, Instant::now());
                    if self.len.is_some_and(|len| self.sent >= len) {
                        self.finish();
                    }
                }
                Poll::Ready(None) => self.finish(),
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

    /// Hand over `chunks` MiB, one per `every`, through a [`Tracked`]
    /// stream of known (or unknown) length; returns the activity.
    async fn hand_over(chunks: u64, every: Duration, known_len: bool) -> Activity {
        let a = Activity::new();
        let items = (0..chunks).map(|_| Ok::<_, io::Error>(Bytes::from(vec![0u8; SLICE])));
        let len = known_len.then_some(chunks * SLICE as u64);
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
        let mib = TAIL / SLICE as u64;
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
    }

    /// Time hyper spends waiting for a slow *producer* (an `open_write`
    /// stream fed by a slow computation) drains nothing that is still
    /// buffered below hyper, so it must not stretch the tail allowance:
    /// that would leave a server that never answers undetected for as long
    /// as the producer took to make the last [`TAIL`] bytes (hours, for a
    /// slow writer).
    #[tokio::test(start_paused = true)]
    async fn producer_pauses_do_not_stretch_the_tail_allowance() {
        for known_len in [true, false] {
            let a = Activity::new();
            // 8 MiB, the producer making one MiB per second; hyper (this
            // loop) takes each chunk at once, so nothing is left buffered.
            let items = futures::stream::unfold(0u64, |i| async move {
                if i == 8 {
                    return None;
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
                Some((Ok::<_, io::Error>(Bytes::from(vec![0u8; SLICE])), i + 1))
            });
            let len = known_len.then_some(8 * SLICE as u64);
            let mut t = Tracked::new(Box::pin(items), a.clone(), len);
            for _ in 0..8 {
                t.next().await.unwrap().unwrap();
            }
            if !known_len {
                assert!(t.next().await.is_none());
            }
            assert_eq!(a.last(), Instant::now(), "known length: {known_len}");
        }
        // Drain pacing (hyper slow to come back) still counts, producer
        // pauses in between do not: 3 MiB, each taking 200 ms of producer
        // time and then 300 ms for hyper to come back for the next.
        let a = Activity::new();
        let items = futures::stream::unfold(0u64, |i| async move {
            if i == 3 {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
            Some((Ok::<_, io::Error>(Bytes::from(vec![0u8; SLICE])), i + 1))
        });
        let mut t = Tracked::new(Box::pin(items), a.clone(), Some(3 * SLICE as u64));
        for i in 0..3 {
            if i > 0 {
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
            t.next().await.unwrap().unwrap();
        }
        assert_eq!(a.last() - Instant::now(), Duration::from_millis(600));
    }

    /// Producer-paced time counts as drain time (a backlog in the kernel's
    /// send buffer drains meanwhile), but only up to the activity's producer
    /// credit, and never more than the wall-clock tail time.
    #[tokio::test(start_paused = true)]
    async fn producer_paced_time_counts_up_to_the_credit() {
        let credit = Activity::for_idle_timeout(Some(Duration::from_secs(1))).producer_credit;
        assert_eq!(credit, Duration::from_secs(2));
        for (every_ms, expected) in [(250, Duration::from_millis(1250)), (1000, credit)] {
            let a = Activity::for_idle_timeout(Some(Duration::from_secs(1)));
            // 6 MiB, one MiB per `every_ms` of producer time, taken at once.
            let items = futures::stream::unfold(0u64, move |i| async move {
                if i == 6 {
                    return None;
                }
                tokio::time::sleep(Duration::from_millis(every_ms)).await;
                Some((Ok::<_, io::Error>(Bytes::from(vec![0u8; SLICE])), i + 1))
            });
            let mut t = Tracked::new(Box::pin(items), a.clone(), Some(6 * SLICE as u64));
            for _ in 0..6 {
                t.next().await.unwrap().unwrap();
            }
            // Wall-clock tail: first to last handover, 5 x `every_ms`.
            assert_eq!(a.last() - Instant::now(), expected, "{every_ms} ms");
        }
        assert_eq!(
            Activity::for_idle_timeout(None).producer_credit,
            Duration::ZERO
        );
    }

    #[tokio::test(start_paused = true)]
    async fn deferral_never_moves_the_clock_back() {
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
