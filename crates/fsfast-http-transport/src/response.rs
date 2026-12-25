//! Responses: status/headers access and efficient body collection.
//!
//! * [`Response::bytes`] collects a body with at most one copy: a body that
//!   arrives in a single chunk is returned as is; with a known
//!   `Content-Length` the chunks are copied into one pre-sized buffer;
//!   otherwise they are gathered and concatenated once at the end (no
//!   repeated regrowth).
//! * [`Response::range_bytes`] returns exactly the bytes of a requested range
//!   whether the server answered 206, 200 (range ignored: the window is cut
//!   out while streaming, and the connection is dropped as soon as the
//!   window is complete) or 416.
//! * [`Response::into_stream`] streams large bodies.
//!
//! A response holds its host's concurrency permit until the body has been
//! collected (so the limit reflects busy connections), except for
//! [`Response::into_stream`], which releases it immediately: a long-lived
//! stream must not starve other requests to the same host.

use std::fmt;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use fsfast_core::{ByteRange, Error, ErrorKind, Result};
use fsfast_engine::aimd::AimdPermit;
use fsfast_engine::retry::retry_after_hint;
use fsfast_engine::stats::{OpKind, RequestRecord, Stats};
use fsfast_engine::tune::host::{HostTuner, Ticket};
use fsfast_engine::tune::observe::Signal;
use fsfast_http_proto::header::{AsHeaderName, ETAG, HeaderMap};
use fsfast_http_proto::{Method, StatusCode, Version};
use futures::stream::BoxStream;
use futures::{Future, Stream, StreamExt};
use tokio::time::{Instant, Sleep};
use url::Url;

use crate::error::from_reqwest;
use crate::idle::Elapsed;
use crate::range::{self, ContentRange, RangeReply};
use crate::wire::legacy::Head;

/// A request the host tuner has been told about and not yet heard the end
/// of. Completing it consumes the guard; dropping it unfinished completes
/// it too, so the tuner never waits for a request that is gone:
///
/// * before the response head arrived (a cancelled request): a failure
///   without bytes;
/// * after it (a body abandoned half-way, e.g. readahead discarded on a
///   seek): the client gave up, the endpoint did not fail, so it completes
///   as a success with the bytes actually read.
pub(crate) struct TuneGuard {
    tuner: Arc<HostTuner>,
    ticket: Ticket,
    /// The request as known so far (the final one is passed to
    /// [`TuneGuard::finish`]).
    pub(crate) record: RequestRecord,
    /// Body bytes handed to the caller so far.
    read: u64,
    /// The head is in and the body is being read.
    in_body: bool,
    done: bool,
}

impl TuneGuard {
    pub(crate) fn new(tuner: Arc<HostTuner>, ticket: Ticket, record: RequestRecord) -> Self {
        TuneGuard {
            tuner,
            ticket,
            record,
            read: 0,
            in_body: false,
            done: false,
        }
    }

    /// The head is in; what follows is the body.
    fn into_body(mut self) -> Self {
        self.in_body = true;
        self
    }

    /// Count body bytes handed out.
    pub(crate) fn add_read(&mut self, n: u64) {
        self.read += n;
    }

    /// Report the end of the request.
    pub(crate) fn finish(
        mut self,
        record: &RequestRecord,
        signal: Signal,
        retry_after: Option<Duration>,
    ) {
        self.done = true;
        self.tuner
            .complete(self.ticket, record, signal, retry_after);
    }

    /// Report the end of the body: `None` when it was read to the end, else
    /// the error that ended it. The sample is the bytes actually read over
    /// the time since issue.
    pub(crate) fn finish_body(mut self, err: Option<&Error>) {
        let (ok, signal, retry_after) = match err {
            None => (true, Signal::None, None),
            Some(e) => (
                false,
                match e.kind() {
                    ErrorKind::Throttled => Signal::Throttle,
                    ErrorKind::Timeout => Signal::Timeout,
                    _ => Signal::MidBody,
                },
                retry_after_hint(e),
            ),
        };
        self.record.bytes_in = self.read;
        self.record.ok = ok;
        let rec = self.record.clone();
        self.finish(&rec, signal, retry_after);
    }

    /// The signal an error reports to the tuner.
    pub(crate) fn signal_of(err: &Error) -> Signal {
        match err.kind() {
            ErrorKind::Throttled => Signal::Throttle,
            ErrorKind::Timeout => Signal::Timeout,
            _ => Signal::Error,
        }
    }

    /// Whether an error status means the server answered and refused the
    /// request (a 404 probe, a failed precondition): the endpoint worked,
    /// so the tuner counts it as a successful request, not a failure.
    pub(crate) fn is_answered(err: &Error) -> bool {
        matches!(
            err.kind(),
            ErrorKind::NotFound
                | ErrorKind::PermissionDenied
                | ErrorKind::AlreadyExists
                | ErrorKind::IsADirectory
                | ErrorKind::NotADirectory
                | ErrorKind::DirectoryNotEmpty
                | ErrorKind::InvalidInput
                | ErrorKind::Unsupported
                | ErrorKind::PreconditionFailed
        )
    }
}

impl Drop for TuneGuard {
    fn drop(&mut self) {
        if !self.done {
            let mut r = self.record.clone();
            if self.in_body {
                r.ok = true;
                r.bytes_in = self.read;
            } else {
                r.ok = false;
                r.bytes_in = 0;
            }
            self.tuner.complete(self.ticket, &r, Signal::None, None);
        }
    }
}

/// A response whose status was accepted (below 400, or explicitly allowed).
pub struct Response {
    /// Read for its body and URL; the rest is in `head`.
    inner: reqwest::Response,
    head: Head,
    permit: Option<AimdPermit>,
    stats: Arc<Stats>,
    path: Arc<str>,
    method: Method,
    /// Longest wait for the next body chunk.
    read_timeout: Option<Duration>,
    /// Read-rate sampling for `stats()` size buckets: when the request was
    /// issued and the body bytes received so far. (Writes are sampled in
    /// `HttpClient::attempt` when the response head arrives.)
    timing: Option<(Instant, u64)>,
    /// The host tuner's view of this request while its body is unread
    /// (reads only; everything else completes when the head arrives).
    tuning: Option<TuneGuard>,
}

impl fmt::Debug for Response {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Response")
            .field("status", &self.head.status)
            .field("version", &self.head.version)
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

/// The bytes of a requested range, see [`Response::range_bytes`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RangeBody {
    /// The bytes; shorter than requested at the end of the representation, or
    /// when a server sent fewer bytes than asked (callers loop if needed).
    pub data: Bytes,
    /// Absolute offset of `data[0]` in the representation.
    pub offset: u64,
    /// Size of the whole representation, if the server stated it.
    pub total: Option<u64>,
    /// Whether the server honoured the range (206/416) rather than sending
    /// the whole representation (200).
    pub ranged: bool,
}

/// What [`Response::range_into`] wrote into the caller's buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RangeFill {
    /// Bytes written to the start of the destination; fewer than its length
    /// at the end of the representation, or when a server sent fewer bytes
    /// than asked (callers loop if needed).
    pub len: usize,
    /// Absolute offset of the first byte written.
    pub offset: u64,
    /// Size of the whole representation, if the server stated it.
    pub total: Option<u64>,
    /// Whether the server honoured the range (206/416) rather than sending
    /// the whole representation (200).
    pub ranged: bool,
}

impl Response {
    pub(crate) fn new(
        inner: reqwest::Response,
        head: Head,
        permit: AimdPermit,
        stats: Arc<Stats>,
        path: Arc<str>,
        method: Method,
        read_timeout: Option<Duration>,
    ) -> Self {
        Response {
            inner,
            head,
            permit: Some(permit),
            stats,
            path,
            method,
            read_timeout,
            timing: None,
            tuning: None,
        }
    }

    /// Record a read-rate sample (bytes of the body over the time since
    /// `started`) when the body has been read to its end.
    pub(crate) fn with_transfer_timing(mut self, started: Instant) -> Self {
        self.timing = Some((started, 0));
        self
    }

    /// Attach the host tuner's ticket: it completes when the body ends.
    pub(crate) fn with_tuning(mut self, tuning: Option<TuneGuard>) -> Self {
        self.tuning = tuning.map(TuneGuard::into_body);
        self
    }

    /// Body bytes this response is expected to carry (`Content-Length`;
    /// `None` for HEAD, 204, 304 or an unknown length).
    pub(crate) fn expected_body_len(&self) -> Option<u64> {
        self.body_len_hint()
    }

    /// The status code.
    pub fn status(&self) -> StatusCode {
        self.head.status
    }

    /// The response headers.
    pub fn headers(&self) -> &HeaderMap {
        &self.head.headers
    }

    /// The final URL, after redirects.
    pub fn url(&self) -> &Url {
        self.inner.url()
    }

    /// The HTTP version spoken.
    pub fn version(&self) -> Version {
        self.head.version
    }

    /// The fsfast path errors from this response report.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// A header value as text (`None` if absent or not visible ASCII).
    pub fn header_str(&self, name: impl AsHeaderName) -> Option<&str> {
        self.head.headers.get(name).and_then(|v| v.to_str().ok())
    }

    /// `Content-Length` from the header (also meaningful for HEAD responses).
    pub fn content_length(&self) -> Option<u64> {
        range::content_length(&self.head.headers)
    }

    /// The parsed `Content-Range` header.
    pub fn content_range(&self) -> Option<ContentRange> {
        range::content_range(&self.head.headers)
    }

    /// The `ETag` header.
    pub fn etag(&self) -> Option<&str> {
        self.header_str(ETAG)
    }

    /// Bytes the body will carry. fsfast never decompresses, so
    /// `Content-Length` is exact even with a content coding.
    fn body_len_hint(&self) -> Option<u64> {
        if self.method == Method::HEAD || matches!(self.head.status.as_u16(), 204 | 304) {
            return None;
        }
        self.content_length()
    }

    /// Report the outcome to the concurrency limiter and release the permit.
    fn finish(&mut self, err: Option<&Error>) {
        if let Some(g) = self.tuning.take() {
            g.finish_body(err);
        }
        if err.is_none()
            && let Some((started, bytes)) = self.timing.take()
        {
            self.stats
                .record_transfer(OpKind::Read, bytes, started.elapsed());
        }
        if let Some(p) = self.permit.take() {
            match err {
                None => p.success(),
                Some(e) if matches!(e.kind(), ErrorKind::Timeout | ErrorKind::Throttled) => {
                    p.throttled()
                }
                Some(_) => p.dropped(),
            }
        }
    }

    /// The next chunk of the body, `None` at the end. Fails with `Timeout`
    /// when no data arrives within the client's `read_timeout`.
    pub async fn chunk(&mut self) -> Result<Option<Bytes>> {
        let next = match self.read_timeout {
            None => self.inner.chunk().await,
            Some(t) => match tokio::time::timeout(t, self.inner.chunk()).await {
                Ok(next) => next,
                Err(_) => {
                    let err = Elapsed(t).into_error("reading the response body", &self.path);
                    self.finish(Some(&err));
                    return Err(err);
                }
            },
        };
        match next {
            Ok(Some(c)) => {
                self.stats.add_bytes_read(c.len() as u64);
                if let Some(g) = &mut self.tuning {
                    g.add_read(c.len() as u64);
                }
                if let Some((_, n)) = &mut self.timing {
                    *n += c.len() as u64;
                }
                Ok(Some(c))
            }
            Ok(None) => {
                self.finish(None);
                Ok(None)
            }
            Err(e) => {
                let err = from_reqwest(e, &self.path);
                self.finish(Some(&err));
                Err(err)
            }
        }
    }

    /// Collect the whole body (see the module docs for the copy strategy).
    pub async fn bytes(mut self) -> Result<Bytes> {
        let hint = self.body_len_hint();
        let Some(first) = self.chunk().await? else {
            return Ok(Bytes::new());
        };
        if hint == Some(first.len() as u64) {
            // Whole body in one chunk: no copy. Drain the (empty) end so the
            // connection goes back to the pool and the permit is released.
            self.finish_drain().await?;
            return Ok(first);
        }
        let Some(second) = self.chunk().await? else {
            return Ok(first);
        };
        match hint {
            Some(len) => {
                let mut buf = presized(len, &self.path)?;
                buf.extend_from_slice(&first);
                buf.extend_from_slice(&second);
                while let Some(c) = self.chunk().await? {
                    buf.extend_from_slice(&c);
                }
                Ok(Bytes::from(buf))
            }
            None => {
                let mut parts = vec![first, second];
                while let Some(c) = self.chunk().await? {
                    parts.push(c);
                }
                Ok(concat(&parts))
            }
        }
    }

    /// Read past the end of a body whose bytes have all been received.
    async fn finish_drain(&mut self) -> Result<()> {
        while let Some(c) = self.chunk().await? {
            if !c.is_empty() {
                return Err(Error::protocol("response body longer than Content-Length")
                    .with_path(&*self.path));
            }
        }
        Ok(())
    }

    /// Collect at most `limit` bytes of the body; the rest is not read (the
    /// connection is then closed instead of reused).
    pub async fn bytes_truncated(self, limit: usize) -> Result<Bytes> {
        self.bytes_window(0, Some(limit as u64)).await
    }

    /// Skip `skip` bytes of the body and collect the next `take` bytes (all
    /// remaining bytes for `None`). Stops reading as soon as the window is
    /// complete.
    pub async fn bytes_window(mut self, skip: u64, take: Option<u64>) -> Result<Bytes> {
        if skip == 0 && take.is_none() {
            return self.bytes().await;
        }
        if take == Some(0) {
            return Ok(Bytes::new());
        }
        let mut to_skip = skip;
        let mut parts: Vec<Bytes> = Vec::new();
        let mut got = 0u64;
        while let Some(mut c) = self.chunk().await? {
            if to_skip > 0 {
                let n = to_skip.min(c.len() as u64);
                to_skip -= n;
                c = c.slice(n as usize..);
                if c.is_empty() {
                    continue;
                }
            }
            if let Some(t) = take {
                let left = t - got;
                if (c.len() as u64) >= left {
                    parts.push(c.slice(..left as usize));
                    break;
                }
            }
            got += c.len() as u64;
            parts.push(c);
        }
        // When the window completed before the end of the body, release the
        // permit now; dropping the response then closes the connection.
        self.finish(None);
        Ok(match parts.len() {
            0 => Bytes::new(),
            1 => parts.pop().unwrap_or_default(),
            _ => concat(&parts),
        })
    }

    /// The bytes `requested` selects, from the response to a GET that carried
    /// `Range: requested` (see [`Request::range`](crate::Request::range)).
    ///
    /// * 206: the body is validated against `Content-Range` and sliced to the
    ///   requested window (servers may return a larger range).
    /// * 200: the server ignored the range; the window is cut out of the full
    ///   body while streaming, without buffering what precedes it.
    /// * 416: the range starts at or beyond the end: empty.
    pub async fn range_bytes(self, requested: ByteRange) -> Result<RangeBody> {
        let reply = range::classify_range_response(self.status(), self.headers(), requested)
            .map_err(|e| e.with_path(&*self.path))?;
        match reply {
            RangeReply::NotSatisfiable { total } => {
                let offset = range::requested_window(requested, total).map_or(0, |w| w.start);
                Ok(RangeBody {
                    data: Bytes::new(),
                    offset,
                    total,
                    ranged: true,
                })
            }
            RangeReply::Partial { start, len, total } => {
                let path = self.path.clone();
                let body = self.bytes().await?;
                if len.is_some_and(|l| l != body.len() as u64) {
                    return Err(Error::protocol(format!(
                        "206 body has {} bytes but Content-Range announced {}",
                        body.len(),
                        len.unwrap_or(0)
                    ))
                    .with_path(&*path));
                }
                let served = start..start + body.len() as u64;
                let wanted = range::requested_window(requested, total).unwrap_or(served.clone());
                if wanted.start < served.start
                    || (wanted.start > served.end)
                    || (wanted.start == served.end && wanted.end > wanted.start && !body.is_empty())
                {
                    return Err(Error::protocol(format!(
                        "server returned bytes {}..{} for a request of {:?}",
                        served.start, served.end, requested
                    ))
                    .with_path(&*path));
                }
                let lo = (wanted.start - served.start) as usize;
                let hi = (wanted.end.min(served.end) - served.start) as usize;
                Ok(RangeBody {
                    data: body.slice(lo..hi.max(lo)),
                    offset: wanted.start,
                    total,
                    ranged: true,
                })
            }
            RangeReply::Full { total } => {
                let (skip, take) = match requested {
                    ByteRange::Full => (0, None),
                    ByteRange::Bounded { start, end } => (start, Some(end.saturating_sub(start))),
                    ByteRange::From(s) => (s, None),
                    ByteRange::Suffix(n) => match total {
                        Some(t) => (t.saturating_sub(n), None),
                        None => {
                            // Unknown size: keep the tail while streaming.
                            let body = self.bytes().await?;
                            let keep = (n as usize).min(body.len());
                            let offset = (body.len() - keep) as u64;
                            return Ok(RangeBody {
                                data: body.slice(body.len() - keep..),
                                offset,
                                total: Some(body.len() as u64),
                                ranged: false,
                            });
                        }
                    },
                };
                let data = self.bytes_window(skip, take).await?;
                Ok(RangeBody {
                    data,
                    offset: skip,
                    total,
                    ranged: false,
                })
            }
        }
    }

    /// [`Response::range_bytes`] into caller memory: the bytes `requested`
    /// selects are copied from the body's frames straight to the start of
    /// `dst` as they arrive, at most `dst.len()` of them. No buffer of the
    /// whole body is built, so this is one copy per byte (frame to its
    /// final place) where `range_bytes` followed by a copy into `dst` is
    /// two. Status handling is that of `range_bytes`.
    ///
    /// On error `dst` may be partly overwritten.
    pub async fn range_into(mut self, requested: ByteRange, dst: &mut [u8]) -> Result<RangeFill> {
        let reply = range::classify_range_response(self.status(), self.headers(), requested)
            .map_err(|e| e.with_path(&*self.path))?;
        match reply {
            RangeReply::NotSatisfiable { total } => {
                let offset = range::requested_window(requested, total).map_or(0, |w| w.start);
                Ok(RangeFill {
                    len: 0,
                    offset,
                    total,
                    ranged: true,
                })
            }
            RangeReply::Partial { start, len, total } => {
                // Without a total (`bytes a-b/*`) the window of a suffix
                // request is unknown: what the server served is it.
                let wanted = range::requested_window(requested, total);
                let from = wanted.as_ref().map_or(start, |w| w.start);
                let bad_window = from < start
                    || len.is_some_and(|l| {
                        let served_end = start + l;
                        from > served_end
                            || (from == served_end
                                && l > 0
                                && wanted.as_ref().is_some_and(|w| w.end > w.start))
                    });
                if bad_window {
                    return Err(Error::protocol(format!(
                        "server returned bytes from {start} ({} of them) for a request of {requested:?}",
                        len.map_or_else(|| "?".to_owned(), |l| l.to_string()),
                    ))
                    .with_path(&*self.path));
                }
                let take = wanted.map_or(dst.len() as u64, |w| w.end - w.start);
                let take = take.min(dst.len() as u64) as usize;
                let (n, body, complete) = self.fill(from - start, &mut dst[..take]).await?;
                if complete && len.is_some_and(|l| l != body) {
                    return Err(Error::protocol(format!(
                        "206 body has {body} bytes but Content-Range announced {}",
                        len.unwrap_or(0)
                    ))
                    .with_path(&*self.path));
                }
                Ok(RangeFill {
                    len: n,
                    offset: from,
                    total,
                    ranged: true,
                })
            }
            RangeReply::Full { total } => {
                let (skip, take) = match requested {
                    ByteRange::Full => (0, None),
                    ByteRange::Bounded { start, end } => (start, Some(end.saturating_sub(start))),
                    ByteRange::From(s) => (s, None),
                    ByteRange::Suffix(n) => match total {
                        Some(t) => (t.saturating_sub(n), None),
                        None => {
                            // Unknown size: the tail is only known at the
                            // end of the body, so it has to be buffered.
                            let body = self.bytes().await?;
                            let keep = (n as usize).min(body.len());
                            let tail = &body[body.len() - keep..];
                            let len = tail.len().min(dst.len());
                            dst[..len].copy_from_slice(&tail[..len]);
                            return Ok(RangeFill {
                                len,
                                offset: (body.len() - keep) as u64,
                                total: Some(body.len() as u64),
                                ranged: false,
                            });
                        }
                    },
                };
                let take = take.map_or(dst.len() as u64, |t| t.min(dst.len() as u64)) as usize;
                let (n, _, _) = self.fill(skip, &mut dst[..take]).await?;
                Ok(RangeFill {
                    len: n,
                    offset: skip,
                    total,
                    ranged: false,
                })
            }
        }
    }

    /// Skip `skip` bytes of the body, then copy frames into `dst` until it
    /// is full or the body ends. Returns the bytes written, the body bytes
    /// received, and whether the body was read to its end (then the
    /// connection is reusable; otherwise it is closed when `self` drops, as
    /// in [`Response::bytes_window`]).
    async fn fill(&mut self, skip: u64, dst: &mut [u8]) -> Result<(usize, u64, bool)> {
        let hint = self.body_len_hint();
        let mut to_skip = skip;
        let mut seen = 0u64;
        let mut n = 0usize;
        while n < dst.len() {
            let Some(c) = self.chunk().await? else {
                return Ok((n, seen, true));
            };
            seen += c.len() as u64;
            let mut c = &c[..];
            if to_skip > 0 {
                let s = to_skip.min(c.len() as u64) as usize;
                to_skip -= s as u64;
                c = &c[s..];
            }
            let m = c.len().min(dst.len() - n);
            dst[n..n + m].copy_from_slice(&c[..m]);
            n += m;
            if m < c.len() {
                // More body than the caller wants: stop reading.
                self.finish(None);
                return Ok((n, seen, false));
            }
        }
        // `dst` is full. When that was the whole body (the usual case: the
        // server sent exactly the range asked for), read its end so the
        // connection goes back to the pool and the permit is released.
        if hint == Some(seen) {
            self.finish_drain().await?;
            return Ok((n, seen, true));
        }
        if hint.is_none()
            && !dst.is_empty()
            && let None = self.chunk().await?
        {
            return Ok((n, seen, true));
        }
        self.finish(None);
        Ok((n, seen, false))
    }

    /// Stream the body. Releases the host's concurrency permit right away.
    /// The stream fails with `Timeout` when no data arrives within the
    /// client's `read_timeout`.
    pub fn into_stream(mut self) -> BodyStream {
        // The tuner hears the end of the stream (its bytes and time), not
        // the head: the permit goes back now, the ticket at the end.
        let tuning = self.tuning.take();
        self.finish(None);
        let path = self.path.clone();
        let stats = self.stats.clone();
        let idle = self
            .read_timeout
            .map(|t| (t, Box::pin(tokio::time::sleep(t))));
        BodyStream {
            inner: self.inner.bytes_stream().boxed(),
            stats,
            path,
            idle,
            done: false,
            tuning,
        }
    }
}

/// A buffer of exactly `len` bytes capacity, failing cleanly (instead of
/// aborting) when a bogus `Content-Length` asks for more memory than exists.
/// A `Vec` converts into `Bytes` without copying.
fn presized(len: u64, path: &str) -> Result<Vec<u8>> {
    let n = usize::try_from(len).map_err(|_| {
        Error::new(
            ErrorKind::Io,
            format!("response of {len} bytes does not fit in memory"),
        )
        .with_path(path)
    })?;
    let mut v: Vec<u8> = Vec::new();
    v.try_reserve_exact(n).map_err(|_| {
        Error::new(
            ErrorKind::Io,
            format!("cannot allocate {len} bytes for the response"),
        )
        .with_path(path)
    })?;
    Ok(v)
}

fn concat(parts: &[Bytes]) -> Bytes {
    let total: usize = parts.iter().map(Bytes::len).sum();
    let mut buf = BytesMut::with_capacity(total);
    for p in parts {
        buf.extend_from_slice(p);
    }
    buf.freeze()
}

/// A response body as a stream of chunks, see [`Response::into_stream`].
pub struct BodyStream {
    inner: BoxStream<'static, reqwest::Result<Bytes>>,
    stats: Arc<Stats>,
    path: Arc<str>,
    /// The read timeout and the timer of the current wait.
    idle: Option<(Duration, Pin<Box<Sleep>>)>,
    /// Ended (by a timeout): yields nothing more.
    done: bool,
    /// The host tuner's view of the request until the stream ends or is
    /// dropped.
    tuning: Option<TuneGuard>,
}

impl fmt::Debug for BodyStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BodyStream")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl Stream for BodyStream {
    type Item = Result<Bytes>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.done {
            return Poll::Ready(None);
        }
        let this = &mut *self;
        match this.inner.poll_next_unpin(cx) {
            Poll::Pending => {
                // Only a wait for the server counts: a consumer that polls
                // late finds the data buffered and never times out.
                if let Some((t, timer)) = this.idle.as_mut()
                    && timer.as_mut().poll(cx).is_ready()
                {
                    let t = *t;
                    this.done = true;
                    let err = Elapsed(t).into_error("reading the response body", &this.path);
                    if let Some(g) = this.tuning.take() {
                        g.finish_body(Some(&err));
                    }
                    return Poll::Ready(Some(Err(err)));
                }
                Poll::Pending
            }
            Poll::Ready(None) => {
                if let Some(g) = this.tuning.take() {
                    g.finish_body(None);
                }
                Poll::Ready(None)
            }
            Poll::Ready(Some(Ok(c))) => {
                if let Some(g) = &mut this.tuning {
                    g.add_read(c.len() as u64);
                }
                if let Some((t, timer)) = this.idle.as_mut() {
                    timer.as_mut().reset(Instant::now() + *t);
                }
                this.stats.add_bytes_read(c.len() as u64);
                Poll::Ready(Some(Ok(c)))
            }
            Poll::Ready(Some(Err(e))) => {
                let err = from_reqwest(e, &this.path);
                if let Some(g) = this.tuning.take() {
                    g.finish_body(Some(&err));
                }
                Poll::Ready(Some(Err(err)))
            }
        }
    }
}
