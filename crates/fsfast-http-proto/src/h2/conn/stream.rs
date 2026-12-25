//! What a connection keeps for one stream, and for the streams it reset.

use std::collections::{HashMap, VecDeque};

use super::types::limits::RESET_MEMORY;

/// A stream that is open, half-closed, or closed with content that the
/// reader has not taken yet.
#[derive(Debug, Default)]
pub(super) struct Stream {
    pub(super) head_request: bool,
    /// We sent `END_STREAM`, or the server takes no more.
    pub(super) local_closed: bool,
    /// The server sent `END_STREAM`.
    pub(super) remote_closed: bool,
    /// The final response head arrived.
    pub(super) response: bool,
    pub(super) interims: u32,
    /// What we may still send; below 0 after a smaller
    /// `SETTINGS_INITIAL_WINDOW_SIZE`.
    pub(super) send_window: i64,
    /// What the server may still send.
    pub(super) recv_window: i64,
    /// Octets taken by the reader and not yet given back.
    pub(super) consumed: u64,
    /// Whether a `WINDOW_UPDATE` is due.
    pub(super) update_due: bool,
    /// Octets handed out that the reader has not taken.
    pub(super) unconsumed: u64,
    pub(super) delivered: u64,
    /// The small `DATA` frames that are unread: where each ends among the
    /// delivered octets, and its cost.
    pub(super) small: VecDeque<(u64, u32)>,
    /// The cost of `small`.
    pub(super) small_cost: u64,
    /// The length the response's content must have, and how much came.
    pub(super) expected: Option<u64>,
    pub(super) received: u64,
    /// Octets of the request's content still to send, if it said.
    pub(super) send_left: Option<u64>,
}

impl Stream {
    /// Whether both directions have ended.
    pub(super) fn closed(&self) -> bool {
        self.local_closed && self.remote_closed
    }

    /// `len` octets were handed out; `cost` is that of a small frame.
    pub(super) fn deliver(&mut self, len: u64, cost: u32) {
        self.delivered = self.delivered.saturating_add(len);
        self.unconsumed = self.unconsumed.saturating_add(len);
        if cost > 0 {
            self.small.push_back((self.delivered, cost));
            self.small_cost += u64::from(cost);
        }
    }

    /// The reader took `n` octets. Returns how many of them were unread, and
    /// the cost of the small frames that are read now.
    pub(super) fn take(&mut self, n: u64) -> (u64, u64) {
        let n = n.min(self.unconsumed);
        self.unconsumed -= n;
        let taken = self.delivered - self.unconsumed;
        let mut freed = 0;
        while let Some(&(end, cost)) = self.small.front() {
            if end > taken {
                break;
            }
            freed += u64::from(cost);
            self.small.pop_front();
        }
        self.small_cost = self.small_cost.saturating_sub(freed);
        (n, freed)
    }
}

/// A stream we reset. What the server sent before it knew may still arrive.
#[derive(Debug)]
pub(super) struct Reset {
    /// `DATA` octets that still fit the stream's window.
    pub(super) window: i64,
    /// `HEADERS`, `RST_STREAM` and `WINDOW_UPDATE` frames that cost nothing.
    pub(super) free: u8,
}

/// The last [`RESET_MEMORY`] streams we reset.
#[derive(Debug, Default)]
pub(super) struct Resets {
    map: HashMap<u32, Reset>,
    order: VecDeque<u32>,
}

impl Resets {
    pub(super) fn insert(&mut self, id: u32, window: i64) {
        let reset = Reset { window, free: 3 };
        if self.map.insert(id, reset).is_none() {
            self.order.push_back(id);
            if self.order.len() > RESET_MEMORY
                && let Some(old) = self.order.pop_front()
            {
                self.map.remove(&old);
            }
        }
    }

    pub(super) fn get_mut(&mut self, id: u32) -> Option<&mut Reset> {
        self.map.get_mut(&id)
    }

    pub(super) fn len(&self) -> usize {
        self.map.len()
    }
}
