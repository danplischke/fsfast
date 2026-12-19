//! Fetching ahead of reads that jump in a repeating pattern: the requests for
//! what [`Jumps`] forecasts.

use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use std::time::Duration;

use bytes::Bytes;

use super::{Ctx, Fetch};
use crate::sm::jumps::Jumps;
use crate::tune::signals::ReadaheadStats;

/// Shorter reads are left alone: they come in large numbers, and looking for
/// a pattern in them would cost more than it finds.
const SHORTEST: usize = 16 << 10;

/// Where reads are faster than this there is no round trip to save (local
/// files, memory), and a wrong forecast would only cost.
const WORTHWHILE: Duration = Duration::from_millis(1);

#[derive(Default)]
pub(super) struct JumpAhead {
    jumps: Jumps,
    /// By number of the piece.
    fetches: BTreeMap<u64, Fetch>,
    /// The fastest read that went to the server.
    fastest: Option<Duration>,
}

impl JumpAhead {
    pub(super) fn applies(ctx: &Ctx, n: usize) -> bool {
        n >= SHORTEST && !ctx.is_large(n)
    }

    /// A read that asked the server took this long.
    pub(super) fn took(&mut self, time: Duration) {
        self.fastest = Some(self.fastest.map_or(time, |fastest| fastest.min(time)));
    }

    /// Note the read of `n` bytes at `pos`, start the requests for what
    /// should come after it (at most `most` bytes), and return its data if it
    /// was forecast. `None` after a wrong forecast or a failed request: then
    /// it has to be read as if nothing had happened.
    pub(super) async fn read(
        &mut self,
        ctx: &Ctx,
        pos: u64,
        n: usize,
        most: u64,
        stats: Option<&ReadaheadStats>,
    ) -> Option<Bytes> {
        let fast = self.fastest.is_some_and(|fastest| fastest < WORTHWHILE);
        if fast || ctx.read_beside.load(Ordering::Relaxed) {
            self.clear(stats);
            return None;
        }
        let end = pos + n as u64;
        let piece = self.jumps.observe(pos, n as u64);
        if !self.jumps.found() {
            self.clear(stats);
            return None;
        }
        let fetch = piece.and_then(|piece| self.fetches.remove(&piece));
        let hit = fetch.filter(|fetch| {
            let covers = fetch.start <= pos && end <= fetch.end;
            if let (false, Some(stats)) = (covers, stats) {
                stats.add_wasted(fetch.end - fetch.start);
            }
            covers
        });
        if hit.is_some() {
            self.jumps.confirm();
        }
        // Before waiting, so that they are on their way together.
        self.start(ctx, most, stats);
        let mut hit = hit?;
        let from = usize::try_from(pos - hit.start).ok()?;
        match hit.ready().await {
            Ok(data) => Some(data.slice(from..from + n)),
            Err(error) => {
                tracing::debug!(pos, %error, "fetching ahead of a jump failed");
                None
            }
        }
    }

    fn start(&mut self, ctx: &Ctx, most: u64, stats: Option<&ReadaheadStats>) {
        // One request is the read itself.
        let count = self.jumps.ahead().min(ctx.concurrency.saturating_sub(1));
        let mut bytes: u64 = self.fetches.values().map(|f| f.end - f.start).sum();
        while self.fetches.len() < count {
            let Some(forecast) = self.jumps.forecast(ctx.size) else {
                break;
            };
            let len = forecast.end - forecast.start;
            bytes += len;
            let Ok(len) = usize::try_from(len) else { break };
            if bytes > most {
                break;
            }
            let Some(guard) = ctx.budget.try_acquire(len) else {
                break;
            };
            self.jumps.take();
            if let Some(stats) = stats {
                stats.add_prefetched(len as u64);
            }
            let fetch = Fetch::spawn_speculative(ctx, forecast.start, len, guard);
            self.fetches.insert(forecast.piece, fetch);
        }
    }

    /// End every request and forget what was fetched.
    pub(super) fn clear(&mut self, stats: Option<&ReadaheadStats>) {
        if let Some(stats) = stats {
            let wasted: u64 = self.fetches.values().map(|f| f.end - f.start).sum();
            if wasted > 0 {
                stats.add_wasted(wasted);
            }
        }
        self.fetches.clear();
    }
}
