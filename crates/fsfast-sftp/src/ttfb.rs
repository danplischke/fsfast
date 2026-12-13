//! Time to first byte of SFTP requests.
//!
//! Each request is stamped when it is queued to the session's writer task
//! ([`crate::session::Session::start_call`]) and its reply when the reader
//! task has assembled the reply's first bytes, so neither a slow caller
//! (pipelined WRITE statuses are reaped lazily) nor waiting before the send
//! counts. When an awaited request completes inside a [`scope`], its TTFB is
//! noted there; the scope keeps the first one. That gives:
//!
//! - path operations (`run`): the operation's first reply, e.g. the STAT of
//!   `info`, the OPENDIR of `ls`, the OPEN of `cat_file`;
//! - a pipelined `read_at`/download: its first READ reply;
//! - one WRITE: that WRITE's reply.
//!
//! This is the same quantity HTTP backends record (request sent to response
//! head), which the sweep's network check needs (every request pays the
//! RTT). The value travels through a task-local so no call signature
//! changes; outside a scope nothing is noted.

use std::cell::Cell;
use std::future::Future;
use std::time::Duration;

tokio::task_local! {
    /// The first TTFB noted inside the current [`scope`].
    static FIRST: Cell<Option<Duration>>;
}

/// Note one request's time to first byte (only the scope's first counts).
pub(crate) fn note(ttfb: Duration) {
    let _ = FIRST.try_with(|c| {
        if c.get().is_none() {
            c.set(Some(ttfb));
        }
    });
}

/// Run `fut`, returning its output and the time to first byte of the first
/// request that completed inside it (`None` if none did).
pub(crate) async fn scope<F: Future>(fut: F) -> (F::Output, Option<Duration>) {
    FIRST
        .scope(Cell::new(None), async {
            let out = fut.await;
            (out, FIRST.with(Cell::get))
        })
        .await
}
