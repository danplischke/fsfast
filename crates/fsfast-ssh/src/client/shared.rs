//! What the driver task, the two halves of the channel and the handle
//! share: the queue of received data and the state of the connection.

use std::collections::VecDeque;
use std::sync::atomic::AtomicBool;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::task::Waker;

use super::driver::Incoming;
use super::error::ClientError;
use crate::transport::NegotiatedAlgorithms;

/// The state behind the mutex. Every critical section is a few moves; the
/// driver takes the lock once per socket read, not per packet.
pub(super) struct State {
    /// Received and not yet taken by the reader.
    pub queue: VecDeque<Incoming>,
    /// The data bytes in `queue`.
    pub queued_bytes: usize,
    /// The reader, waiting for an item or the end.
    pub reader_waker: Option<Waker>,
    /// The driver, waiting for room in the queue or a request below.
    pub driver_waker: Option<Waker>,
    /// Tasks waiting for the connection to end.
    pub done_wakers: Vec<Waker>,
    /// The driver has stopped reading the socket until the reader has
    /// taken the queue down to half its limit.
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

pub(super) struct Shared {
    state: Mutex<State>,
    /// A writer has sent EOF or closed the channel: data after that is
    /// the caller's mistake. Outside the mutex so that a send does not
    /// take the lock.
    pub write_ended: AtomicBool,
    /// The driver stops reading the socket above this.
    pub recv_queue_bytes: usize,
}

impl Shared {
    pub fn new(
        recv_queue_bytes: usize,
        negotiated: Option<NegotiatedAlgorithms>,
        kex_count: u64,
    ) -> Self {
        Self {
            state: Mutex::new(State {
                queue: VecDeque::new(),
                queued_bytes: 0,
                reader_waker: None,
                driver_waker: None,
                done_wakers: Vec::new(),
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
            write_ended: AtomicBool::new(false),
            recv_queue_bytes,
        }
    }

    /// The state. A poisoned lock is taken anyway: no critical section
    /// leaves the state half-changed.
    pub fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Queues `item` for the reader and wakes it. Returns whether the
    /// queue is now above its limit.
    pub fn push(&self, item: Incoming) -> bool {
        let waker;
        let full;
        {
            let mut state = self.lock();
            if state.reader_gone {
                return false;
            }
            state.queued_bytes += item.data_len();
            state.queue.push_back(item);
            full = state.queued_bytes > self.recv_queue_bytes;
            if full {
                state.driver_stalled = true;
            }
            waker = state.reader_waker.take();
        }
        if let Some(waker) = waker {
            waker.wake();
        }
        full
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
        let (reader, done) = {
            let mut state = self.lock();
            state.finished = true;
            state.error = error;
            state.driver_waker = None;
            (
                state.reader_waker.take(),
                std::mem::take(&mut state.done_wakers),
            )
        };
        if let Some(waker) = reader {
            waker.wake();
        }
        for waker in done {
            waker.wake();
        }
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
