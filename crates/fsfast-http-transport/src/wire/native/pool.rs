//! Idle HTTP/1.1 connections (plan 7.4).
//!
//! A connection is here only between two requests: it is put back by the code
//! that read its response to the end, and by nothing else. Whoever drops a
//! connection instead closes it, so a cancelled request cannot leave one here
//! in an unknown state.

use std::collections::HashMap;
use std::future::poll_fn;
use std::pin::Pin;
use std::sync::{Arc, Weak};
use std::task::Poll;
use std::time::Duration;

use parking_lot::Mutex;
use tokio::io::{AsyncRead, ReadBuf};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use super::h1::Conn;

/// The most idle connections are kept per origin, and for how long.
#[derive(Debug)]
pub(crate) struct Pool {
    state: Arc<Mutex<State>>,
    per_host: usize,
    idle_timeout: Option<Duration>,
}

#[derive(Debug, Default)]
struct State {
    /// The most recently used last.
    idle: HashMap<Arc<str>, Vec<Idle>>,
    /// Closes expired connections; it ends when there are none.
    reaper: Option<JoinHandle<()>>,
}

#[derive(Debug)]
struct Idle {
    conn: Conn,
    since: Instant,
}

impl Drop for Pool {
    fn drop(&mut self) {
        let mut state = self.state.lock();
        if let Some(r) = state.reaper.take() {
            r.abort();
        }
        state.idle.clear();
    }
}

impl Pool {
    pub(crate) fn new(per_host: usize, idle_timeout: Option<Duration>) -> Self {
        Pool {
            state: Arc::default(),
            per_host,
            idle_timeout,
        }
    }

    /// The most recently used connection to `key` that is still usable.
    /// Expired and closed ones met on the way are closed.
    pub(crate) async fn checkout(&self, key: &str) -> Option<Conn> {
        loop {
            let idle = {
                let mut state = self.state.lock();
                let list = state.idle.get_mut(key)?;
                let idle = list.pop();
                if list.is_empty() {
                    state.idle.remove(key);
                }
                idle?
            };
            if expired(idle.since, self.idle_timeout, Instant::now()) {
                continue;
            }
            let mut conn = idle.conn;
            if quiet(&mut conn).await {
                return Some(conn);
            }
            tracing::debug!(key, "idle connection closed or spoken on: discarded");
        }
    }

    /// Keep `conn` for the next request to `key`. The caller has read its
    /// last response to the end and left nothing in its buffer.
    pub(crate) fn put(&self, key: &Arc<str>, conn: Conn) {
        if self.per_host == 0 || self.idle_timeout == Some(Duration::ZERO) {
            return;
        }
        // Closed outside the lock.
        let _oldest;
        let mut state = self.state.lock();
        let list = state.idle.entry(key.clone()).or_default();
        _oldest = (list.len() >= self.per_host).then(|| list.remove(0));
        list.push(Idle {
            conn,
            since: Instant::now(),
        });
        if let Some(timeout) = self.idle_timeout
            && state.reaper.as_ref().is_none_or(JoinHandle::is_finished)
            // A response can be dropped outside a runtime; the next checkout
            // then finds what has expired.
            && tokio::runtime::Handle::try_current().is_ok()
        {
            state.reaper = Some(fsfast_core::task::spawn(reap(
                Arc::downgrade(&self.state),
                timeout,
            )));
        }
    }
}

fn expired(since: Instant, timeout: Option<Duration>, now: Instant) -> bool {
    timeout.is_some_and(|t| now.saturating_duration_since(since) >= t)
}

/// Close what has expired, sleep until the next one does, and end when none
/// is left or the pool is gone.
async fn reap(state: Weak<Mutex<State>>, timeout: Duration) {
    loop {
        let next = {
            let Some(state) = state.upgrade() else { return };
            let mut expired_now = Vec::new();
            let mut state = state.lock();
            let now = Instant::now();
            let mut oldest: Option<Instant> = None;
            state.idle.retain(|_, list| {
                // In order of use: the expired ones are in front.
                let n = list
                    .iter()
                    .take_while(|i| expired(i.since, Some(timeout), now))
                    .count();
                expired_now.extend(list.drain(..n));
                if let Some(first) = list.first() {
                    oldest = Some(oldest.map_or(first.since, |o| o.min(first.since)));
                }
                !list.is_empty()
            });
            let next = oldest.and_then(|o| o.checked_add(timeout));
            if next.is_none() {
                state.reaper = None;
            }
            drop(state);
            drop(expired_now);
            next
        };
        match next {
            Some(at) => tokio::time::sleep_until(at).await,
            None => return,
        }
    }
}

/// Whether the peer has said nothing since the last response: one read that
/// does not wait, through TLS where there is TLS. End of stream,
/// `close_notify` and data all mean the connection is not to be used again;
/// TLS records without data (tickets, KeyUpdate) are taken in by the way.
async fn quiet(conn: &mut Conn) -> bool {
    let mut octet = [0u8; 1];
    // One turn of the scheduler, in which the I/O driver takes in what has
    // happened to the socket: without it a close that has arrived may not be
    // seen yet, and a request would go out on a dead connection.
    tokio::task::yield_now().await;
    // Unconstrained: an exhausted task budget must not look like a quiet peer.
    tokio::task::unconstrained(poll_fn(|cx| {
        let mut buf = ReadBuf::new(&mut octet);
        Poll::Ready(
            Pin::new(&mut conn.stream)
                .poll_read(cx, &mut buf)
                .is_pending(),
        )
    }))
    .await
}
