//! The HTTP/1.1 driver (plan 7.5): one request and its response on one
//! connection, without a task of its own. The request future owns the
//! connection, writes and reads at the same time, and hands the connection to
//! the response body; dropping either closes it.

use std::collections::VecDeque;
use std::future::{Future, poll_fn};
use std::io::{self, IoSlice};
use std::pin::{Pin, pin};
use std::task::{Context, Poll, ready};

use bytes::{Buf, Bytes, BytesMut};
use futures::FutureExt;
use futures::stream::{BoxStream, StreamExt};
use tokio::io::{AsyncReadExt, AsyncWrite, AsyncWriteExt};

use fsfast_http_proto::h1::{CHUNK_END, ChunkedEncoder, DecodeError, ResponseHead, ResponseParser};
use fsfast_http_proto::{Method, StatusCode, Version};

use super::connect::Stream;
use crate::idle::Activity;

/// The most that is read from the socket at once; a connection starts with
/// [`FIRST_READ`] and doubles while reads fill what it offers.
const MAX_READ: usize = 256 << 10;
const FIRST_READ: usize = 8 << 10;

/// What a server may send while the rest of a request body is still being
/// written after its (successful) final response: the response is not read on
/// beyond this until the body is out.
const EARLY_RESPONSE: usize = 256 << 10;

/// One connection, between requests or during one.
pub(crate) struct Conn {
    pub(super) stream: Box<dyn Stream>,
    /// Octets read and not yet taken.
    pub(super) rbuf: BytesMut,
    /// The last response was HTTP/1.0: no chunked request may follow.
    pub(super) http10: bool,
    /// A read failed while the request was still being written: an end of
    /// stream seen afterwards does not complete a body.
    pub(super) read_failed: bool,
    read_size: usize,
}

impl std::fmt::Debug for Conn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Conn")
            .field("buffered", &self.rbuf.len())
            .field("http10", &self.http10)
            .finish_non_exhaustive()
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        // `close_notify` and FIN, as far as the socket takes them at once
        // (RFC 9112, 9.8: a client sends a closure alert before closing). A
        // request cut off here lacks its end: its framing says so.
        let _ = tokio::task::unconstrained(self.stream.shutdown()).now_or_never();
    }
}

impl Conn {
    pub(super) fn new(stream: Box<dyn Stream>) -> Self {
        Conn {
            stream,
            rbuf: BytesMut::new(),
            http10: false,
            read_failed: false,
            read_size: FIRST_READ,
        }
    }

    /// Read what has arrived into the buffer; `Ok(0)` is the end of the
    /// stream.
    pub(super) fn poll_fill(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<usize>> {
        if self.rbuf.capacity() - self.rbuf.len() < self.read_size / 2 {
            self.rbuf.reserve(self.read_size);
        }
        let n = ready!(pin!(self.stream.read_buf(&mut self.rbuf)).poll(cx))?;
        if n >= self.read_size / 2 {
            self.read_size = (self.read_size * 2).min(MAX_READ);
        }
        Poll::Ready(Ok(n))
    }
}

/// Where the content of a request comes from.
pub(super) enum Source {
    /// Built when the first octet of it is wanted, so that a one-shot stream
    /// stays with the caller until then.
    Later(Box<dyn FnOnce() -> io::Result<BoxStream<'static, io::Result<Bytes>>> + Send>),
    Stream(BoxStream<'static, io::Result<Bytes>>),
    Done,
}

/// A request on its way out. It outlives a connection that took none of it,
/// so that it can go out on another.
pub(super) struct Upload {
    /// What is framed and not yet written, the head first.
    queue: VecDeque<Bytes>,
    source: Source,
    chunked: Option<ChunkedEncoder>,
    /// The head is still alone in the queue: the first piece of content is
    /// asked for, so that both can go out in one write.
    head_alone: bool,
    /// Octets the connection has taken.
    pub(super) accepted: u64,
    pub(super) done: bool,
}

/// Why a request could not be written.
pub(super) enum UploadError {
    /// The connection.
    Write(io::Error),
    /// The caller's content.
    Source(io::Error),
}

impl Upload {
    pub(super) fn new(head: Vec<u8>, source: Source, chunked: bool) -> Self {
        let mut queue = VecDeque::with_capacity(4);
        queue.push_back(Bytes::from(head));
        Upload {
            queue,
            source,
            chunked: chunked.then(ChunkedEncoder::new),
            head_alone: true,
            accepted: 0,
            done: false,
        }
    }

    /// Frame the next piece of content.
    fn refill(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if let Source::Later(_) = self.source {
            let Source::Later(build) = std::mem::replace(&mut self.source, Source::Done) else {
                return Poll::Ready(Ok(()));
            };
            self.source = Source::Stream(build()?);
        }
        let Source::Stream(stream) = &mut self.source else {
            return Poll::Ready(Ok(()));
        };
        let invalid = |e| io::Error::new(io::ErrorKind::InvalidData, e);
        match ready!(stream.poll_next_unpin(cx)) {
            Some(Err(e)) => return Poll::Ready(Err(e)),
            Some(Ok(piece)) if piece.is_empty() => return Poll::Ready(Ok(())),
            Some(Ok(piece)) => match &mut self.chunked {
                Some(encoder) => {
                    if let Some(line) = encoder.chunk(piece.len()).map_err(invalid)? {
                        self.queue
                            .push_back(Bytes::copy_from_slice(line.as_bytes()));
                        self.queue.push_back(piece);
                        self.queue.push_back(Bytes::from_static(CHUNK_END));
                    }
                }
                None => self.queue.push_back(piece),
            },
            None => {
                if let Some(encoder) = &mut self.chunked {
                    self.queue
                        .push_back(Bytes::from_static(encoder.finish().map_err(invalid)?));
                }
                self.source = Source::Done;
            }
        }
        self.head_alone = false;
        Poll::Ready(Ok(()))
    }

    /// Write on until everything is out and flushed. Holds at most one piece
    /// of content beyond what the connection has taken.
    pub(super) fn poll_send(
        &mut self,
        cx: &mut Context<'_>,
        stream: &mut Box<dyn Stream>,
        activity: &Activity,
    ) -> Poll<Result<(), UploadError>> {
        let mut stream = Pin::new(stream);
        loop {
            if self.done {
                return Poll::Ready(Ok(()));
            }
            if (self.queue.is_empty() || self.head_alone) && !matches!(self.source, Source::Done) {
                match self.refill(cx) {
                    Poll::Ready(Ok(())) => continue,
                    Poll::Ready(Err(e)) => return Poll::Ready(Err(UploadError::Source(e))),
                    // The producer is not ready: what is queued goes out.
                    Poll::Pending if self.queue.is_empty() => {
                        ready!(stream.as_mut().poll_flush(cx)).map_err(UploadError::Write)?;
                        return Poll::Pending;
                    }
                    Poll::Pending => self.head_alone = false,
                }
            }
            if self.queue.is_empty() {
                ready!(stream.as_mut().poll_flush(cx)).map_err(UploadError::Write)?;
                self.done = true;
                continue;
            }
            let mut slices = [IoSlice::new(&[]); 4];
            let mut n = 0;
            for (slot, piece) in slices.iter_mut().zip(&self.queue) {
                *slot = IoSlice::new(piece);
                n += 1;
            }
            let slices = slices.get(..n).unwrap_or_default();
            let mut written = ready!(stream.as_mut().poll_write_vectored(cx, slices))
                .map_err(UploadError::Write)?;
            if written == 0 {
                return Poll::Ready(Err(UploadError::Write(io::ErrorKind::WriteZero.into())));
            }
            activity.touch();
            self.accepted = self.accepted.saturating_add(written as u64);
            while let Some(front) = self.queue.front_mut() {
                if written < front.len() {
                    front.advance(written);
                    break;
                }
                written -= front.len();
                self.queue.pop_front();
            }
        }
    }
}

/// Why an exchange ended without a response.
#[derive(Debug)]
pub(super) enum Failure {
    /// The connection failed or ended.
    Connection(io::Error),
    /// The response is not one we take.
    Response(DecodeError),
    /// The caller's content failed.
    Content(io::Error),
    /// An HTTP/1.0 server answered a request whose content, of unknown
    /// length, it cannot have read.
    Http10Answer,
}

impl Failure {
    /// Whether this is a connection that was closed or reset.
    pub(super) fn is_closed(&self) -> bool {
        use io::ErrorKind as K;
        matches!(self, Failure::Connection(e) if matches!(
            e.kind(),
            K::BrokenPipe
                | K::ConnectionReset
                | K::ConnectionAborted
                | K::NotConnected
                | K::UnexpectedEof
                | K::WriteZero
        ))
    }
}

/// A final response head.
pub(super) struct Answer {
    pub(super) head: ResponseHead,
    /// The whole request was written and flushed.
    pub(super) sent: bool,
}

fn closed_early() -> io::Error {
    io::Error::new(
        io::ErrorKind::UnexpectedEof,
        "connection closed before a response was complete",
    )
}

/// Write the request and read until the head of the final response. A final
/// response that comes first stops the upload, unless it says the request
/// succeeded: then the content is written to its end before the response is
/// handed out, so that no upload is reported done that was not.
pub(super) async fn exchange(
    conn: &mut Conn,
    upload: &mut Upload,
    method: &Method,
    activity: &Activity,
) -> Result<Answer, Failure> {
    let mut parser = ResponseParser::new(method);
    let mut head: Option<ResponseHead> = None;
    let mut write_error: Option<io::Error> = None;
    let mut ended = false;
    poll_fn(|cx| {
        if head.is_none() && write_error.is_none() {
            match upload.poll_send(cx, &mut conn.stream, activity) {
                // A server may answer and close before it has read all: the
                // answer is still looked for.
                Poll::Ready(Err(UploadError::Write(e))) => write_error = Some(e),
                Poll::Ready(Err(UploadError::Source(e))) => {
                    return Poll::Ready(Err(Failure::Content(e)));
                }
                Poll::Ready(Ok(())) | Poll::Pending => {}
            }
        }
        while head.is_none() {
            match parser.parse(&mut conn.rbuf) {
                Err(e) => return Poll::Ready(Err(Failure::Response(e))),
                Ok(Some(h)) => head = Some(h),
                Ok(None) => match conn.poll_fill(cx) {
                    Poll::Ready(Ok(0)) => {
                        let e = write_error.take().unwrap_or_else(closed_early);
                        return Poll::Ready(Err(Failure::Connection(e)));
                    }
                    Poll::Ready(Ok(_)) => {}
                    Poll::Ready(Err(e)) => return Poll::Ready(Err(Failure::Connection(e))),
                    // Nothing of the request was taken, so no response to
                    // it will come.
                    Poll::Pending if upload.accepted == 0 => match write_error.take() {
                        Some(e) => return Poll::Ready(Err(Failure::Connection(e))),
                        None => return Poll::Pending,
                    },
                    Poll::Pending => return Poll::Pending,
                },
            }
        }
        let Some(h) = &head else { return Poll::Pending };
        let answered = |head: &mut Option<ResponseHead>, sent| match head.take() {
            Some(head) => Poll::Ready(Ok(Answer { head, sent })),
            None => Poll::Pending,
        };
        if !upload.done {
            if h.version == Version::HTTP_10 && upload.chunked.is_some() && h.status.as_u16() < 400
            {
                return Poll::Ready(Err(Failure::Http10Answer));
            }
            if h.status.as_u16() >= 300 || h.status == StatusCode::SWITCHING_PROTOCOLS {
                return answered(&mut head, false);
            }
            if let Some(e) = write_error.take() {
                return Poll::Ready(Err(Failure::Connection(e)));
            }
            match upload.poll_send(cx, &mut conn.stream, activity) {
                Poll::Ready(Ok(())) => {}
                Poll::Ready(Err(UploadError::Write(e))) => {
                    return Poll::Ready(Err(Failure::Connection(e)));
                }
                Poll::Ready(Err(UploadError::Source(e))) => {
                    return Poll::Ready(Err(Failure::Content(e)));
                }
                Poll::Pending => {
                    while !ended && conn.rbuf.len() < EARLY_RESPONSE {
                        match conn.poll_fill(cx) {
                            Poll::Ready(Ok(0)) => ended = true,
                            Poll::Ready(Ok(_)) => {}
                            Poll::Ready(Err(_)) => {
                                conn.read_failed = true;
                                ended = true;
                            }
                            Poll::Pending => break,
                        }
                    }
                    return Poll::Pending;
                }
            }
        }
        answered(&mut head, true)
    })
    .await
}
