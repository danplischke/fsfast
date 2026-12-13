//! Time to first byte of path-based operations (metadata compounds).
//!
//! An operation such as `info` or `ls` is recorded once, by
//! [`measure`], with a latency that covers everything it did (connecting a
//! slot, credit waits, retries, several round trips). Its time to first
//! byte is narrower: from handing its first compound to the connection's
//! writer task to the first reply arriving at the reader task
//! ([`crate::client::Ctx::exec`] notes it). That is what the sweep's
//! network check needs (every request pays at least the RTT), and it is
//! the same quantity HTTP backends record (request sent to response head).
//!
//! The value travels from `exec` to `measure` through a task-local, so no
//! operation signature changes; `exec` outside a [`measure`] scope (handles,
//! background work) notes nothing. Handle READs and WRITEs record their own
//! per-request TTFB ([`crate::handle::record_reply`]).

use std::cell::Cell;
use std::future::Future;
use std::time::{Duration, Instant};

use fsfast_core::Result;
use fsfast_engine::stats::{OpKind, RequestRecord, Stats};

tokio::task_local! {
    /// The first compound TTFB noted inside the current [`measure`].
    static FIRST: Cell<Option<Duration>>;
}

/// Note one compound's time to first byte; only the operation's first
/// reply counts (later round trips, e.g. a listing's continuation pages,
/// are part of the transfer, not the first byte).
pub(crate) fn note(ttfb: Duration) {
    let _ = FIRST.try_with(|c| {
        if c.get().is_none() {
            c.set(Some(ttfb));
        }
    });
}

/// Run `fut` as one operation of kind `op` and record it: its latency, and
/// the time to first byte of its first compound when one was answered (an
/// error status such as `STATUS_OBJECT_NAME_NOT_FOUND` is still a reply,
/// as an HTTP 404 is). Counts exactly like [`Stats::measure`] otherwise.
pub(crate) async fn measure<T>(
    stats: &Stats,
    op: OpKind,
    fut: impl Future<Output = Result<T>>,
) -> Result<T> {
    let start = Instant::now();
    let (res, ttfb) = FIRST
        .scope(Cell::new(None), async {
            let res = fut.await;
            (res, FIRST.with(Cell::get))
        })
        .await;
    let latency = start.elapsed();
    match op {
        // A READ/WRITE record would add a payload sample (size bucket) of
        // 0 bytes; their payload requests record themselves.
        OpKind::Read | OpKind::Write => stats.record_request(op, latency, res.is_ok()),
        _ => stats.record(&RequestRecord {
            ttfb,
            ..RequestRecord::new(op, latency, res.is_ok())
        }),
    }
    res
}
