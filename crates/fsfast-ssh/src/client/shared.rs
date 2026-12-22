//! What the driver task, the two halves of the channel and the handle
//! share: the queue of received data and the state of the connection.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::task::Waker;

use tokio::sync::Notify;

use super::driver::Incoming;
use super::error::ClientError;
use crate::transport::NegotiatedAlgorithms;

/// The state behind the mutex. Every critical section is a few moves; the
/// driver takes the lock once per socket read, not per packet.
pub(super) struct State {
    /// Received and not yet taken by the reader.
    pub queue: VecDeque<Incoming>,
    /// What `queue` costs: see [`Incoming::cost`].
    pub queued_bytes: usize,
    /// The most `queued_bytes` and `queue.len()` have been.
    pub queued_bytes_peak: usize,
    pub queue_len_peak: usize,
    /// The reader, waiting for an item or the end.
    pub reader_waker: Option<Waker>,
    /// The driver, waiting for room in the queue or a request below.
    pub driver_waker: Option<Waker>,
    /// The queue is above `recv_queue_bytes`: the driver sends no window
    /// adjustment until the reader has taken it down to half of that.
    pub window_held: bool,
    /// The queue is above `recv_queue_limit`: the driver has stopped
    /// reading the socket until the reader has taken it down to half of
    /// that.
    pub driver_stalled: bool,
    /// The reader was dropped: received data is discarded.
    pub reader_gone: bool,
    /// The handle asked for a disconnect, or was dropped.
    pub disconnect: bool,
    /// The handle asked for a key exchange.
    pub rekey: bool,
    /// The driver has ended; `error` says how (`None`: in good order).
    pub finished: bool,
    pub error: Option<ClientError>,
    /// The algorithms of the latest key exchange.
    pub negotiated: Option<NegotiatedAlgorithms>,
    /// Key exchanges completed on this connection.
    pub kex_count: u64,
    /// The subsystem's exit status, if the server sent one.
    pub exit_status: Option<u32>,
}

/// The most the buffers of a connection have held: what the tests of the
/// bounds read ([`ConnectionHandle::buffer_peaks`](super::ConnectionHandle::buffer_peaks)).
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BufferPeaks {
    /// Bytes waiting for the socket in the transport's output buffer.
    pub output: usize,
    /// The capacity of that buffer.
    pub output_capacity: usize,
    /// Bytes of payloads held back by a key exchange.
    pub held: usize,
    /// The cost of the items waiting for the reader: their data bytes
    /// and [`RECV_ITEM_OVERHEAD`](super::RECV_ITEM_OVERHEAD) for each.
    pub recv_queue_cost: usize,
    /// The number of items waiting for the reader.
    pub recv_queue_items: usize,
}

pub(super) struct Shared {
    state: Mutex<State>,
    /// Wakes the tasks that wait for the connection to end. A waiter
    /// that is dropped takes itself off the list, so waiting again and
    /// again (a `select!` loop) holds nothing.
    pub done: Notify,
    /// The driver's part of [`BufferPeaks`]; atomics, so that noting them
    /// once per turn of the driver takes no lock.
    output_peak: AtomicUsize,
    output_capacity_peak: AtomicUsize,
    held_peak: AtomicUsize,
    /// A writer has sent EOF or closed the channel: data after that is
    /// the caller's mistake. Outside the mutex so that a send does not
    /// take the lock.
    pub write_ended: AtomicBool,
    /// The driver holds the window back above this.
    pub recv_queue_bytes: usize,
    /// The driver stops reading the socket above this.
    pub recv_queue_limit: usize,
}

/// What the reader's queue asks of the driver after a push.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Fill {
    /// No window adjustment for now.
    pub window_held: bool,
    /// No reading of the socket for now.
    pub stalled: bool,
}

impl Shared {
    pub fn new(
        recv_queue_bytes: usize,
        recv_queue_limit: usize,
        negotiated: Option<NegotiatedAlgorithms>,
        kex_count: u64,
    ) -> Self {
        Self {
            state: Mutex::new(State {
                queue: VecDeque::new(),
                queued_bytes: 0,
                queued_bytes_peak: 0,
                queue_len_peak: 0,
                reader_waker: None,
                driver_waker: None,
                window_held: false,
                driver_stalled: false,
                reader_gone: false,
                disconnect: false,
                rekey: false,
                finished: false,
                error: None,
                negotiated,
                kex_count,
                exit_status: None,
            }),
            done: Notify::new(),
            output_peak: AtomicUsize::new(0),
            output_capacity_peak: AtomicUsize::new(0),
            held_peak: AtomicUsize::new(0),
            write_ended: AtomicBool::new(false),
            recv_queue_bytes,
            // Never below the mark at which the window is held.
            recv_queue_limit: recv_queue_limit.max(recv_queue_bytes),
        }
    }

    /// Notes what the transport's buffers hold now.
    pub fn note_transport(&self, output: usize, output_capacity: usize, held: usize) {
        self.output_peak.fetch_max(output, Ordering::Relaxed);
        self.output_capacity_peak
            .fetch_max(output_capacity, Ordering::Relaxed);
        self.held_peak.fetch_max(held, Ordering::Relaxed);
    }

    pub fn buffer_peaks(&self) -> BufferPeaks {
        let state = self.lock();
        BufferPeaks {
            output: self.output_peak.load(Ordering::Relaxed),
            output_capacity: self.output_capacity_peak.load(Ordering::Relaxed),
            held: self.held_peak.load(Ordering::Relaxed),
            recv_queue_cost: state.queued_bytes_peak,
            recv_queue_items: state.queue_len_peak,
        }
    }

    /// The state. A poisoned lock is taken anyway: no critical section
    /// leaves the state half-changed.
    pub fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Queues `item` for the reader and wakes it. Returns what the queue
    /// asks of the driver now.
    pub fn push(&self, item: Incoming) -> Fill {
        let waker;
        let fill;
        {
            let mut state = self.lock();
            if state.reader_gone || item.is_empty_data() {
                // Nobody to read it, or nothing in it: an empty piece of
                // data costs the server no window, so it must not cost
                // us a place in the queue either.
                return Fill {
                    window_held: state.window_held,
                    stalled: state.driver_stalled,
                };
            }
            state.queued_bytes += item.cost();
            state.queue.push_back(item);
            state.queued_bytes_peak = state.queued_bytes_peak.max(state.queued_bytes);
            state.queue_len_peak = state.queue_len_peak.max(state.queue.len());
            if state.queued_bytes > self.recv_queue_bytes {
                state.window_held = true;
            }
            if state.queued_bytes > self.recv_queue_limit {
                state.driver_stalled = true;
            }
            fill = Fill {
                window_held: state.window_held,
                stalled: state.driver_stalled,
            };
            waker = state.reader_waker.take();
        }
        if let Some(waker) = waker {
            waker.wake();
        }
        fill
    }

    /// Wakes the driver, if it waits.
    pub fn wake_driver(&self) {
        let waker = self.lock().driver_waker.take();
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    /// Marks the connection as ended and wakes everyone.
    pub fn finish(&self, error: Option<ClientError>) {
        let reader = {
            let mut state = self.lock();
            state.finished = true;
            state.error = error;
            state.driver_waker = None;
            state.reader_waker.take()
        };
        if let Some(waker) = reader {
            waker.wake();
        }
        self.done.notify_waiters();
    }

    /// [`Self::finish`] with `error`, unless the connection has ended
    /// already.
    pub fn finish_if_unfinished(&self, error: ClientError) {
        if self.lock().finished {
            return;
        }
        self.finish(Some(error));
    }

    /// The error a sender gets once the driver has gone.
    pub fn send_error(&self) -> ClientError {
        let state = self.lock();
        match &state.error {
            Some(e) => e.clone(),
            None if state.disconnect => ClientError::closed(),
            None => ClientError::channel_closed(),
        }
    }
}
