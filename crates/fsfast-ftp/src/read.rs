//! Reading files.
//!
//! # One transfer, many reads
//!
//! FTP has no request for a range. `REST` sets where a download starts and
//! nothing sets where it ends, so a new place in a file costs three round
//! trips and a data connection, and stopping early costs whatever the server
//! sent meanwhile. The readers above ([`ReadHandle`]) ask for adjacent parts
//! with several concurrent `read_at` calls in no certain order. Answering
//! each with a download of its own would be slow and wasteful.
//!
//! So a [`Reader`] keeps [`Stream`]s: downloads that go on from read to
//! read. A read that begins where a stream will be, or not far behind that,
//! waits for its turn on it and takes its bytes straight from the socket;
//! what lies between is discarded. Other reads start a stream. While a
//! stream is being started its first byte is still open, and reads of
//! earlier parts move it back. A stream without a reader is parked: the next
//! read may continue it, and until then the pool may take its connection.
//!
//! What the server sends in vain after a small read is what fits into the
//! buffers of a new connection, 64 to 128 KiB. Making them smaller was
//! measured and does not help (docs/phases/ftp-plan.md, 6.2).
//!
//! Nothing runs in the background for a stream. Whoever has the [`Turn`]
//! reads; dropping it, also by cancelling the read, passes it on.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::{BufMut, Bytes, BytesMut};
use fsfast_core::{Error, ErrorKind, FileInfo, IoHints, ReadHandle, Result};
use parking_lot::Mutex;
use tokio::sync::oneshot;

use crate::control::{Control, Data, receive};
use crate::error::{code, is_refusal};
use crate::fs::FtpFileSystem;
use crate::pool::{Lease, Pool};

/// Size and number of the parts a large read is split into. They all come
/// from one stream, so this is how much of the result is prepared ahead.
const PART: usize = 1 << 20;
const PARTS: usize = 4;

/// The longest stretch that is discarded to reach a read. Two parts: then
/// the parts of one read find the same stream in whatever order they come.
/// It is also about what three round trips of 10 ms are worth at 100 MB/s.
const REACH: u64 = 2 * PART as u64;

/// The longest stretch ahead of a download at work that a large read waits
/// for. A caller that reads on in the file asks for its next block while the
/// last parts of this one are still to be asked for, so the gap closes; a
/// second download would cost a connection, `REST` and `RETR`.
const AHEAD: u64 = 8 * PART as u64;

/// How far before a read of `start..end` a download at work may be.
fn reach_of(reach: u64, start: u64, end: u64) -> u64 {
    match end - start >= PART as u64 {
        true => reach.max(AHEAD),
        false => reach,
    }
}

/// How long a large read that would skip part of a parked download waits
/// first. The parts of one block are asked for on two threads, in any order,
/// and the first to arrive must not throw away what the others want.
const GATHER: Duration = Duration::from_millis(1);

/// The longest start of a file that is discarded where `REST` does not work.
const REACH_WITHOUT_RESTART: u64 = 16 << 20;

/// An open file.
#[derive(Debug)]
pub(crate) struct Reader {
    shared: Arc<Shared>,
    info: FileInfo,
}

#[derive(Debug)]
struct Shared {
    fs: FtpFileSystem,
    path: String,
    /// `path` as it is sent.
    argument: Vec<u8>,
    /// Size at open. Nothing is asked for beyond it.
    size: u64,
    state: Mutex<State>,
}

#[derive(Debug, Default)]
struct State {
    streams: BTreeMap<u64, Stream>,
    next_id: u64,
}

impl State {
    /// End the streams that nobody reads.
    fn end_parked(&mut self, pool: &Pool) {
        self.streams.retain(|_, stream| match stream.at {
            At::Parked(_, ticket) => {
                pool.evict(ticket);
                false
            }
            _ => true,
        });
    }
}

/// One download and the reads that wait for it.
#[derive(Debug)]
struct Stream {
    at: At,
    /// By offset; they do not overlap.
    waiting: BTreeMap<u64, Waiter>,
}

#[derive(Debug)]
enum At {
    /// It can still start anywhere.
    Open,
    /// Someone has the turn, or is starting the stream, and will leave it at
    /// this offset.
    Busy(u64),
    /// Nobody reads. It is at this offset; the pool has it under the ticket.
    Parked(u64, u64),
}

#[derive(Debug)]
struct Waiter {
    end: u64,
    turn: oneshot::Sender<Result<Turn>>,
}

impl Stream {
    /// How much would be discarded before a read of `start..end` on this
    /// stream, if it can take it. `reach` is the most that may be.
    fn gap(&mut self, start: u64, end: u64, reach: u64) -> Option<u64> {
        // Cancelled reads are no longer in the way.
        self.waiting.retain(|_, waiter| !waiter.turn.is_closed());
        let previous = self.waiting.range(..=start).next_back();
        let next = self.waiting.range(start..).next().map(|(start, _)| *start);
        if next.is_some_and(|next| next < end) {
            return None;
        }
        let gap = match (previous, &self.at) {
            (Some((_, previous)), _) => start.checked_sub(previous.end)?,
            (None, At::Busy(at) | At::Parked(at, _)) => start.checked_sub(*at)?,
            (None, At::Open) => next?.checked_sub(end)?,
        };
        let reach = match self.at {
            At::Parked(..) => reach,
            At::Open | At::Busy(_) => reach_of(reach, start, end),
        };
        (gap <= reach).then_some(gap)
    }
}

/// The right to read from a stream.
#[derive(Debug)]
struct Turn {
    shared: Arc<Shared>,
    stream: u64,
    /// `None` before the start and after a failure, which ends the stream.
    transfer: Option<Transfer>,
}

impl Drop for Turn {
    fn drop(&mut self) {
        self.shared.pass_on(self.stream, self.transfer.take());
    }
}

/// A download in progress.
#[derive(Debug)]
pub(crate) struct Transfer {
    lease: Lease,
    data: Data,
    /// Offset in the file of the next byte.
    position: u64,
}

impl Transfer {
    async fn receive<B: BufMut + Send>(&mut self, into: &mut B) -> Result<usize> {
        let limit = self.lease.control.timeout();
        let n = receive("a file", &mut self.data, into, limit).await?;
        self.position += n as u64;
        Ok(n)
    }

    /// Fill `out` with the bytes from `start`. `false` if the data ended
    /// before that.
    async fn deliver<B: BufMut + Send>(&mut self, start: u64, out: &mut B) -> Result<bool> {
        if self.position < start {
            let mut waste = BytesMut::with_capacity(64 << 10);
            while self.position < start {
                waste.clear();
                let gap = usize::try_from(start - self.position).unwrap_or(usize::MAX);
                let part = gap.min(waste.capacity());
                if self.receive(&mut (&mut waste).limit(part)).await? == 0 {
                    return Ok(false);
                }
            }
        }
        while out.has_remaining_mut() {
            if self.receive(out).await? == 0 {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// After the end of the data: what the server says about it.
    async fn finish(mut self) -> Result<()> {
        let verdict = self.lease.control.finish("RETR", self.data).await;
        self.lease.give_back();
        verdict.map(drop)
    }

    /// End the download and give the connection back, in the background. At
    /// the end of the file the server is done and needs no `ABOR`.
    pub(crate) fn retire(self, at_end: bool) {
        let runtime = self.lease.pool.runtime.get().cloned();
        let Some(runtime) = runtime else { return };
        runtime.spawn(self.end(at_end));
    }

    /// [`Transfer::retire`], waited for.
    pub(crate) async fn end(mut self, at_end: bool) {
        // The file may have grown since it was opened.
        if at_end && matches!(self.receive(&mut [0u8; 1].as_mut_slice()).await, Ok(0)) {
            let _ = self.finish().await;
        } else if self.lease.control.abort(self.data).await.is_ok() {
            self.lease.give_back();
        }
    }
}

impl Shared {
    /// The longest gap that is skipped. Where `REST` does not work, going on
    /// is always cheaper than starting again.
    fn reach(&self) -> u64 {
        match self.fs.pool.server.can_restart() {
            true => REACH,
            false => REACH_WITHOUT_RESTART,
        }
    }

    /// Find a stream for a read of `start..end`. The turn comes through the
    /// receiver; if none comes, the read has to look again. With a `Turn` in
    /// the result the stream is new and the caller has to start it, or, if it
    /// has a transfer, to drop it after [`GATHER`].
    fn find(
        self: &Arc<Self>,
        start: u64,
        end: u64,
    ) -> (Option<Turn>, oneshot::Receiver<Result<Turn>>) {
        let (turn, receiver) = oneshot::channel();
        let waiter = Waiter { end, turn };
        let (pool, reach) = (&self.fs.pool, self.reach());
        let mut state = self.state.lock();
        loop {
            let streams = state.streams.iter_mut();
            let usable =
                streams.filter_map(|(id, s)| s.gap(start, end, reach).map(|gap| (gap, *id)));
            let Some((_, id)) = usable.min() else { break };
            let Some(stream) = state.streams.get_mut(&id) else {
                break;
            };
            let At::Parked(_, ticket) = stream.at else {
                stream.waiting.insert(start, waiter);
                return (None, receiver);
            };
            let Some(transfer) = pool.unpark(ticket) else {
                // The pool needed the connection.
                state.streams.remove(&id);
                continue;
            };
            if end - start >= PART as u64 && start > transfer.position {
                stream.at = At::Busy(transfer.position);
                stream.waiting.insert(start, waiter);
                drop(state);
                return (Some(self.turn(id, Some(transfer))), receiver);
            }
            stream.at = At::Busy(end);
            drop(state);
            let _ = waiter.turn.send(Ok(self.turn(id, Some(transfer))));
            return (None, receiver);
        }
        // This read is elsewhere, so nobody will come back for what is
        // parked. Ending it now lets its connection be ready again sooner.
        state.end_parked(pool);
        let id = state.next_id;
        state.next_id += 1;
        let stream = Stream {
            at: At::Open,
            waiting: BTreeMap::from([(start, waiter)]),
        };
        state.streams.insert(id, stream);
        drop(state);
        (Some(self.turn(id, None)), receiver)
    }

    fn turn(self: &Arc<Self>, stream: u64, transfer: Option<Transfer>) -> Turn {
        Turn {
            shared: self.clone(),
            stream,
            transfer,
        }
    }

    /// Start the download of stream `id` where its first read begins.
    async fn start(&self, id: u64) -> Result<Transfer> {
        let mut lease = self.fs.pool.get().await?;
        match self.start_on(&mut lease.control, id).await {
            Ok((data, position)) => Ok(Transfer {
                lease,
                data,
                position,
            }),
            Err(e) => {
                lease.give_back();
                Err(e)
            }
        }
    }

    async fn start_on(&self, control: &mut Control, id: u64) -> Result<(Data, u64)> {
        let server = &self.fs.pool.server;
        if !server.restart_is_proven() && server.can_restart() {
            self.test_restart(control).await?;
        }
        control.set_image(true).await?;
        let to = control.passive(server).await?;
        // Now it has to be known where: the reads that came during the
        // round trip are counted in.
        let mut start = self.settle(id);
        if !server.can_restart() {
            if start > REACH_WITHOUT_RESTART {
                return Err(Error::unsupported(format!(
                    "reading from byte {start}: the server cannot start a download inside \
                     of a file (REST), and more than {REACH_WITHOUT_RESTART} bytes would be \
                     discarded"
                )));
            }
            start = 0;
        }
        let argument = Some(&*self.argument);
        let data = control
            .transfer_to(to, server, "RETR", argument, start)
            .await?;
        Ok((data, start))
    }

    /// Some servers accept `REST` and then send the file from its start, so
    /// that every read would return wrong bytes. A server that lists `REST
    /// STREAM` promises that it works (RFC 3659, 5.4). Any other is tested
    /// once: from the end of a file there must be nothing.
    async fn test_restart(&self, control: &mut Control) -> Result<()> {
        let server = &self.fs.pool.server;
        let listed = control.features().get("REST").unwrap_or_default();
        if listed.to_ascii_uppercase().contains("STREAM") {
            server.set_restart(true);
            return Ok(());
        }
        let more = control
            .has_bytes_at(server, &self.argument, self.size)
            .await?;
        server.set_restart(more != Some(true));
        match more {
            Some(_) => Ok(()),
            // Refused, as it should be, but the connection is used up.
            None => Err(Error::connection("testing REST").with_retryable(true)),
        }
    }

    /// Fix the start of stream `id`: where its first read begins.
    fn settle(&self, id: u64) -> u64 {
        let mut state = self.state.lock();
        let Some(stream) = state.streams.get_mut(&id) else {
            return 0;
        };
        let first = stream.waiting.first_key_value();
        let start = first.map_or(0, |(start, _)| *start);
        stream.at = At::Busy(start);
        start
    }

    /// The stream could not be started: so many reads, so many failures.
    fn fail(&self, id: u64, error: &Error) {
        let stream = self.state.lock().streams.remove(&id);
        for waiter in stream.into_iter().flat_map(|s| s.waiting.into_values()) {
            let _ = waiter.turn.send(Err(copy(error)));
        }
    }

    /// A turn on stream `id` has ended. Give it to the next read in reach;
    /// without one, park the stream. Reads out of reach, and all of them if
    /// there is no `transfer`, are sent to look for another stream by
    /// dropping their senders.
    fn pass_on(self: &Arc<Self>, id: u64, transfer: Option<Transfer>) {
        let mut state = self.state.lock();
        let Some(transfer) = transfer else {
            state.streams.remove(&id);
            return;
        };
        let pool = &self.fs.pool;
        if transfer.position >= self.size {
            state.streams.remove(&id);
            return transfer.retire(true);
        }
        let Some(stream) = state.streams.get_mut(&id) else {
            return transfer.retire(false);
        };
        let reach = self.reach();
        while let Some((start, waiter)) = stream.waiting.pop_first() {
            let gap = start.checked_sub(transfer.position);
            let reach = reach_of(reach, start, waiter.end);
            if gap.is_some_and(|gap| gap <= reach) && !waiter.turn.is_closed() {
                stream.at = At::Busy(waiter.end);
                drop(state);
                // If the read was cancelled just now the turn comes back
                // here by being dropped.
                let _ = waiter.turn.send(Ok(self.turn(id, Some(transfer))));
                return;
            }
        }
        let position = transfer.position;
        match pool.park(transfer) {
            Some(ticket) => stream.at = At::Parked(position, ticket),
            None => drop(state.streams.remove(&id)),
        }
    }

    /// Fill `out`, which does not reach past the size, from `offset`. A
    /// failure is retried from the last byte received.
    async fn read<B: BufMut + Send>(self: &Arc<Self>, offset: u64, out: &mut B) -> Result<()> {
        let end = offset + out.remaining_mut() as u64;
        let mut failures = 0;
        loop {
            let left = out.remaining_mut() as u64;
            if left == 0 {
                return Ok(());
            }
            let Err(error) = self.read_once(end - left, end, out).await else {
                return Ok(());
            };
            if (out.remaining_mut() as u64) < left {
                failures = 0;
            }
            failures += 1;
            let policy = &self.fs.retry;
            if !error.is_retryable() || failures >= policy.max_attempts {
                return Err(self.explain(error).await.with_path(&self.path));
            }
            tracing::debug!(path = self.path, %error, failures, "read again");
            tokio::time::sleep(policy.delay_for(failures - 1)).await;
        }
    }

    async fn read_once<B: BufMut + Send>(
        self: &Arc<Self>,
        start: u64,
        end: u64,
        out: &mut B,
    ) -> Result<()> {
        let mut turn = loop {
            let (new, receiver) = self.find(start, end);
            if let Some(mut turn) = new {
                match turn.transfer {
                    Some(_) => tokio::time::sleep(GATHER).await,
                    None => match self.start(turn.stream).await {
                        Ok(transfer) => turn.transfer = Some(transfer),
                        Err(e) => self.fail(turn.stream, &e),
                    },
                }
                // Dropped here, it goes to the first read of the stream,
                // which need not be this one.
            }
            if let Ok(turn) = receiver.await {
                break turn?;
            }
        };
        let Some(transfer) = turn.transfer.as_mut() else {
            return Err(Error::new(ErrorKind::Other, "a turn without a transfer"));
        };
        match transfer.deliver(start, out).await {
            Ok(true) => Ok(()),
            Ok(false) => {
                let position = transfer.position;
                if let Some(transfer) = turn.transfer.take() {
                    transfer.finish().await?;
                }
                Err(self.is_shorter(position))
            }
            Err(e) => {
                // Out of step: closed, not given back.
                turn.transfer = None;
                Err(e)
            }
        }
    }

    fn is_shorter(&self, now: u64) -> Error {
        let message = format!(
            "the file had {} bytes when it was opened and has {now} now",
            self.size
        );
        Error::new(ErrorKind::PreconditionFailed, message)
    }

    /// Why a read was refused for good.
    async fn explain(&self, error: Error) -> Error {
        // 554: the start is not in the file (RFC 1123, 4.1.3.4).
        if !is_refusal(&error) && code(&error) != Some(554) {
            return error;
        }
        match self.fs.exact_size(&self.path).await {
            Ok(Some(now)) if now < self.size => self.is_shorter(now),
            _ => self.fs.why_not_a_file(&self.path, error).await,
        }
    }

    fn close(&self) {
        self.state.lock().end_parked(&self.fs.pool);
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        self.close();
    }
}

/// [`Error`] is not `Clone` because of its source.
fn copy(error: &Error) -> Error {
    let copy = Error::new(error.kind(), error.message()).with_retryable(error.is_retryable());
    let details = error.details().iter().cloned();
    details.fold(copy, Error::with_detail)
}

impl Reader {
    pub(crate) fn new(fs: FtpFileSystem, path: &str, argument: Vec<u8>, info: FileInfo) -> Reader {
        let shared = Arc::new(Shared {
            fs,
            path: path.to_owned(),
            argument,
            size: info.size,
            state: Mutex::default(),
        });
        Reader { shared, info }
    }

    /// How much of `len` bytes from `offset` is in the file.
    fn within(&self, offset: u64, len: usize) -> usize {
        let left = self.shared.size.saturating_sub(offset);
        usize::try_from(left).map_or(len, |left| left.min(len))
    }
}

#[async_trait]
impl ReadHandle for Reader {
    fn info(&self) -> &FileInfo {
        &self.info
    }

    fn io_hints(&self) -> IoHints {
        IoHints {
            request_size: PART,
            max_concurrency: PARTS,
            // Ranges are not merged: reads that are near each other share a
            // stream anyway, and there the gaps take no memory.
            coalesce_gap: 4 << 10,
            ..IoHints::default()
        }
    }

    async fn read_at(&self, offset: u64, len: usize) -> Result<Bytes> {
        let len = self.within(offset, len);
        let mut out = BytesMut::with_capacity(len).limit(len);
        self.shared.read(offset, &mut out).await?;
        Ok(out.into_inner().freeze())
    }

    async fn read_at_into(&self, offset: u64, dst: &mut [u8]) -> Result<usize> {
        let len = self.within(offset, dst.len());
        let mut out = dst.get_mut(..len).unwrap_or_default();
        self.shared.read(offset, &mut out).await?;
        Ok(len)
    }

    fn fills_caller_buffers(&self) -> bool {
        true
    }

    async fn close(&self) -> Result<()> {
        self.shared.close();
        Ok(())
    }
}
