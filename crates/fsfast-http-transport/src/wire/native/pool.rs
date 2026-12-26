//! The pool (plan 7.4): idle HTTP/1.1 connections, and the HTTP/2
//! connections of each origin.
//!
//! An HTTP/1.1 connection is here only between two requests: it is put back
//! by the code that read its response to the end, and by nothing else.
//! Whoever drops a connection instead closes it, so a cancelled request
//! cannot leave one here in an unknown state.
//!
//! An HTTP/2 connection is here for as long as it takes new streams; its own
//! task closes it. [`Origin`] is what requests to one key agree on: how many
//! connect, going by what the last handshake chose, and who gets the next
//! free stream.

use std::collections::HashSet;
use std::future::poll_fn;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use std::task::Poll;
use std::time::Duration;

use parking_lot::Mutex;
use tokio::io::{AsyncRead, ReadBuf};
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use super::OrderedByHistory;
use super::connect::Protocol;
use super::h1::Conn;
use super::h2::H2Conn;

/// The origins without a connection that are remembered beyond this many are
/// dropped with what is known about them.
const MAX_ORIGINS: usize = 1024;

/// The pool keys that are remembered one by one as requiring HTTP/1.1. When
/// one more asks, every key of the client is HTTP/1.1 from then on: nothing
/// that was learnt is lost and the memory stays bounded.
const MAX_HTTP1_KEYS: usize = 4096;

/// The pool keys whose server asked for HTTP/1.1 (`HTTP_1_1_REQUIRED`), kept
/// apart from [`Origin`]s, which are forgotten.
#[derive(Debug, Default)]
pub(crate) struct Http1Marks {
    /// Nothing is ever marked: with prior knowledge there is no fallback.
    never: bool,
    /// Whether any key is marked, so that the usual request takes no lock.
    any: AtomicBool,
    /// The keys, or `None` for all of them.
    keys: Mutex<Option<HashSet<Arc<str>>>>,
}

impl Http1Marks {
    fn new(never: bool) -> Self {
        Http1Marks {
            never,
            any: AtomicBool::new(false),
            keys: Mutex::new(Some(HashSet::new())),
        }
    }

    fn insert(&self, key: &Arc<str>) {
        if self.never {
            return;
        }
        let mut keys = self.keys.lock();
        if let Some(set) = keys.as_mut()
            && !set.contains(key)
        {
            if set.len() < MAX_HTTP1_KEYS {
                tracing::debug!(%key, "the server requires HTTP/1.1");
                set.insert(key.clone());
            } else {
                tracing::warn!("too many servers require HTTP/1.1: it is used for all of them now");
                *keys = None;
            }
        }
        self.any.store(true, Ordering::SeqCst);
    }

    fn contains(&self, key: &str) -> bool {
        self.any.load(Ordering::SeqCst) && self.keys.lock().as_ref().is_none_or(|k| k.contains(key))
    }
}

/// What requests to one pool key share where HTTP/2 may be spoken.
pub(crate) struct Origin {
    /// The pool key.
    key: Arc<str>,
    marks: Arc<Http1Marks>,
    /// Held by one request at a time while it looks for a stream, connects or
    /// waits: the lock is fair, so the longest waiter gets what frees. It is
    /// not held while connecting to an origin that is not known to speak
    /// HTTP/2.
    pub(super) turn: tokio::sync::Mutex<()>,
    /// Something changed that the holder of `turn` may be waiting for.
    pub(super) changed: Notify,
    /// Requests that hold `turn` or wait for it: while there are any, a
    /// free stream is theirs.
    queued: AtomicUsize,
    /// Connection attempts that failed.
    pub(super) failures: AtomicU64,
    pub(super) known: Mutex<Known>,
}

/// One request in [`Origin`]'s queue.
pub(super) struct Queued<'a>(&'a AtomicUsize);

impl Drop for Queued<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[derive(Default)]
pub(crate) struct Known {
    pub(super) h2: Vec<Arc<H2Conn>>,
    /// An attempt to open one connection more failed: none before this.
    pub(super) no_growth_until: Option<Instant>,
    /// What the last handshake chose: a hint for how many connections to
    /// open, never for which protocol to speak (RFC 9113, 3.3).
    pub(super) last: Option<Protocol>,
}

impl Origin {
    fn new(key: Arc<str>, marks: Arc<Http1Marks>) -> Self {
        Origin {
            key,
            marks,
            turn: tokio::sync::Mutex::default(),
            changed: Notify::default(),
            queued: AtomicUsize::new(0),
            failures: AtomicU64::new(0),
            known: Mutex::default(),
        }
    }

    /// Whether requests to this key speak HTTP/1.1 only.
    pub(super) fn http1_required(&self) -> bool {
        self.marks.contains(&self.key)
    }

    /// The server requires HTTP/1.1: mark the key, retire its HTTP/2
    /// connections (their open streams go on).
    pub(super) fn require_http1(&self) {
        // Marked before the lock: a connection that is being added sees the
        // mark under it, or is here to be taken out.
        self.marks.insert(&self.key);
        if !self.http1_required() {
            return;
        }
        let conns = std::mem::take(&mut self.known.lock().h2);
        // Retiring wakes who waits for a stream.
        for conn in conns {
            conn.retire();
        }
    }

    /// Whether there is an HTTP/2 connection to share.
    pub(super) fn has_h2(&self) -> bool {
        !self.known.lock().h2.is_empty()
    }

    /// Whether no request is ahead of a newcomer.
    pub(super) fn unqueued(&self) -> bool {
        self.queued.load(Ordering::SeqCst) == 0
    }

    /// Count the caller among those waiting until the guard is dropped.
    pub(super) fn queue(&self) -> Queued<'_> {
        self.queued.fetch_add(1, Ordering::SeqCst);
        Queued(&self.queued)
    }

    /// Forget a connection.
    pub(super) fn remove(&self, conn: &Arc<H2Conn>) {
        self.known.lock().h2.retain(|c| !Arc::ptr_eq(c, conn));
        self.changed.notify_waiters();
    }
}

/// The most idle connections are kept per origin, and for how long.
pub(crate) struct Pool {
    state: Arc<Mutex<State>>,
    origins: Mutex<OrderedByHistory<Arc<str>, Arc<Origin>>>,
    marks: Arc<Http1Marks>,
    per_host: usize,
    idle_timeout: Option<Duration>,
}

#[derive(Debug, Default)]
struct State {
    /// The most recently used last.
    idle: OrderedByHistory<Arc<str>, Vec<Idle>>,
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
        drop(state);
        // The HTTP/2 connections close once they have no stream.
        for origin in self.origins.lock().values() {
            let conns = origin.known.lock().h2.clone();
            for conn in conns {
                conn.retire();
            }
        }
    }
}

impl Pool {
    /// `fallback`: whether a server that requires HTTP/1.1 gets it.
    pub(crate) fn new(per_host: usize, idle_timeout: Option<Duration>, fallback: bool) -> Self {
        Pool {
            state: Arc::default(),
            origins: Mutex::default(),
            marks: Arc::new(Http1Marks::new(!fallback)),
            per_host,
            idle_timeout,
        }
    }

    /// Idle HTTP/1.1 connections, HTTP/2 connections that take streams, and
    /// the streams open on those.
    #[cfg(feature = "sim")]
    pub(crate) fn state(&self) -> (usize, usize, usize) {
        let idle = self.state.lock().idle.values().map(Vec::len).sum();
        let origins: Vec<_> = self.origins.lock().values().cloned().collect();
        let (mut connections, mut streams) = (0, 0);
        for origin in origins {
            for conn in &origin.known.lock().h2 {
                connections += 1;
                streams += conn.active_streams() as usize;
            }
        }
        (idle, connections, streams)
    }

    /// What is shared by the requests to `key`.
    pub(crate) fn origin(&self, key: &Arc<str>) -> Arc<Origin> {
        let mut origins = self.origins.lock();
        if let Some(origin) = origins.get(key) {
            return origin.clone();
        }
        if origins.len() >= MAX_ORIGINS {
            origins.retain(|_, o| Arc::strong_count(o) > 1 || !o.known.lock().h2.is_empty());
        }
        origins
            .entry(key.clone())
            .or_insert_with(|| Arc::new(Origin::new(key.clone(), self.marks.clone())))
            .clone()
    }

    /// Whether requests to `key` speak HTTP/1.1 only, for the life of the
    /// pool.
    pub(crate) fn http1_required(&self, key: &str) -> bool {
        self.marks.contains(key)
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
