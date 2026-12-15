//! The request-rate gate: the async shell of the throttle governor (loop 1).
//!
//! The governor decides a rate (requests per second) and an optional hold
//! (`Retry-After`); [`RateGate`] enforces them in front of the limiter's
//! permit. Waiters form a FIFO. The head may go at
//! `max(now, hold, last release + interval)` and the waiter at position `p`
//! at `p` intervals after that (a GCRA schedule recomputed from the queue,
//! never fixed at arrival). Every change that can move a slot (a new rate,
//! a hold, a waiter leaving) wakes the waiters to recompute, so a raised or
//! lifted rate reaches the ones already queued, nobody overtakes, and a
//! cancelled waiter gives its place to those behind it.
//!
//! With neither a rate, a hold nor a queue, [`RateGate::acquire`] is one
//! relaxed atomic load: a client that was never throttled pays nothing.
//!
//! Time is [`fsfast_core::clock::monotonic_now`], the engine clock seam.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use fsfast_core::clock::monotonic_now;
use parking_lot::Mutex;
use tokio::sync::Notify;
use tokio::time::Instant;

#[derive(Debug, Default)]
struct Schedule {
    /// Spacing between slots; `None`: unlimited.
    interval: Option<Duration>,
    /// When the latest waiter was let through (the anchor of the pacing).
    last_release: Option<Instant>,
    /// No release before this instant.
    hold: Option<Instant>,
    /// Waiting callers, oldest first (ids).
    queue: VecDeque<u64>,
    next_id: u64,
}

impl Schedule {
    /// The instant waiter `id` may go, or `None` when it is not queued.
    fn slot_of(&self, id: u64, now: Instant) -> Option<Instant> {
        let pos = self.queue.iter().position(|q| *q == id)?;
        let mut head = now;
        if let Some(h) = self.hold {
            head = head.max(h);
        }
        match self.interval {
            Some(iv) => {
                if let Some(last) = self.last_release {
                    head = head.max(last + iv);
                }
                Some(head + iv * u32::try_from(pos).unwrap_or(u32::MAX))
            }
            // No pacing: everyone goes once the hold is over.
            None => Some(head),
        }
    }

    fn is_idle(&self) -> bool {
        self.interval.is_none() && self.hold.is_none() && self.queue.is_empty()
    }
}

/// Paces requests to a rate and holds them until a deadline.
#[derive(Debug, Default)]
pub struct RateGate {
    /// Whether a rate, a hold or a queue may be in force (the fast path).
    active: AtomicBool,
    sched: Mutex<Schedule>,
    /// Woken when a slot may have moved.
    changed: Notify,
}

/// Takes a waiter out of the queue when it finishes or is cancelled.
struct Waiter<'a> {
    gate: &'a RateGate,
    id: u64,
}

impl Drop for Waiter<'_> {
    fn drop(&mut self) {
        let mut s = self.gate.sched.lock();
        // Present only when cancelled: a released waiter left already.
        if let Some(pos) = s.queue.iter().position(|q| *q == self.id) {
            s.queue.remove(pos);
        }
        self.gate.active.store(!s.is_idle(), Ordering::Relaxed);
        drop(s);
        // Those behind may move up (also after a release: their position
        // changed, and with a hold or an open gate they can go now).
        self.gate.changed.notify_waiters();
    }
}

impl RateGate {
    /// A gate that lets everything through.
    pub fn new() -> Self {
        RateGate::default()
    }

    /// Set the rate in requests per second; `None` (or a rate that is not
    /// positive and finite) removes the limit. Queued waiters follow the
    /// new rate at once.
    pub fn set_rate(&self, rate: Option<f64>) {
        let interval = rate
            .filter(|r| r.is_finite() && *r > 0.0)
            .map(|r| Duration::from_secs_f64((1.0 / r).min(86_400.0)));
        let mut s = self.sched.lock();
        s.interval = interval;
        self.active.store(!s.is_idle(), Ordering::Relaxed);
        drop(s);
        self.changed.notify_waiters();
    }

    /// The rate in force, in requests per second.
    pub fn rate(&self) -> Option<f64> {
        self.sched
            .lock()
            .interval
            .map(|i| 1.0 / i.as_secs_f64().max(1e-9))
    }

    /// Hold every caller until `t` (a later hold replaces an earlier one
    /// only if it is later).
    pub fn hold_until(&self, t: Instant) {
        let mut s = self.sched.lock();
        s.hold = Some(s.hold.map_or(t, |h| h.max(t)));
        self.active.store(true, Ordering::Relaxed);
        drop(s);
        self.changed.notify_waiters();
    }

    /// Wait for a slot. Cancellation-safe: a cancelled waiter leaves the
    /// queue and the ones behind it move up.
    pub async fn acquire(&self) {
        if !self.active.load(Ordering::Relaxed) {
            return;
        }
        let id = {
            let mut s = self.sched.lock();
            let id = s.next_id;
            s.next_id += 1;
            s.queue.push_back(id);
            id
        };
        let _waiter = Waiter { gate: self, id };
        loop {
            // Register for wake-ups before reading the schedule so a change
            // between the read and the wait is not missed.
            let notified = self.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let (go, slot) = {
                let now = monotonic_now();
                let mut s = self.sched.lock();
                if s.hold.is_some_and(|h| h <= now) {
                    s.hold = None;
                }
                let slot = s.slot_of(id, now).unwrap_or(now);
                let go = slot <= now;
                if go {
                    // Pacing is measured from the release, and only a
                    // release moves it.
                    s.last_release = Some(now);
                    if let Some(pos) = s.queue.iter().position(|q| *q == id) {
                        s.queue.remove(pos);
                    }
                    self.active.store(!s.is_idle(), Ordering::Relaxed);
                }
                (go, slot)
            };
            if go {
                return;
            }
            // Either arm only means "recompute": the order is immaterial.
            tokio::select! {
                biased;
                () = tokio::time::sleep_until(slot) => {}
                () = &mut notified => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[tokio::test(start_paused = true)]
    async fn unlimited_gate_never_sleeps() {
        let g = RateGate::new();
        let t0 = Instant::now();
        for _ in 0..1000 {
            g.acquire().await;
        }
        assert_eq!(Instant::now(), t0);
        g.set_rate(Some(10.0));
        g.set_rate(None);
        g.acquire().await;
        assert_eq!(Instant::now(), t0, "removing the rate removes the delay");
    }

    #[tokio::test(start_paused = true)]
    async fn paces_at_the_set_rate() {
        let g = RateGate::new();
        g.set_rate(Some(10.0));
        let t0 = Instant::now();
        let mut at = Vec::new();
        for _ in 0..4 {
            g.acquire().await;
            at.push(Instant::now() - t0);
        }
        assert_eq!(at, [ms(0), ms(100), ms(200), ms(300)]);
    }

    #[tokio::test(start_paused = true)]
    async fn hold_until_delays_everyone() {
        let g = Arc::new(RateGate::new());
        let t0 = Instant::now();
        g.hold_until(t0 + ms(500));
        let tasks: Vec<_> = (0..3)
            .map(|_| {
                let g = g.clone();
                tokio::spawn(async move {
                    g.acquire().await;
                    Instant::now() - t0
                })
            })
            .collect();
        for t in tasks {
            assert_eq!(t.await.unwrap(), ms(500));
        }
        // The hold is spent: the gate is free again.
        g.acquire().await;
        assert_eq!(Instant::now() - t0, ms(500));
        // A hold never moves earlier.
        g.hold_until(t0 + ms(900));
        g.hold_until(t0 + ms(700));
        g.acquire().await;
        assert_eq!(Instant::now() - t0, ms(900));
    }

    #[tokio::test(start_paused = true)]
    async fn cancelled_waiter_does_not_block_the_next() {
        let g = Arc::new(RateGate::new());
        g.set_rate(Some(1.0));
        let t0 = Instant::now();
        g.acquire().await; // slot 0
        // A waiter for slot 1 s is cancelled after 10 ms.
        let _ = tokio::time::timeout(ms(10), g.acquire()).await;
        // The next caller waits for slot 2 s at the latest, not forever.
        g.acquire().await;
        let waited = Instant::now() - t0;
        assert!(waited <= Duration::from_secs(2), "{waited:?}");
        assert!(waited >= Duration::from_secs(1), "{waited:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn raising_the_rate_takes_effect_for_the_next_slot() {
        let g = RateGate::new();
        g.set_rate(Some(1.0));
        let t0 = Instant::now();
        g.acquire().await; // slot 0; at 1 req/s the next would be 1 s
        g.set_rate(Some(100.0));
        g.acquire().await;
        assert_eq!(Instant::now() - t0, ms(10), "10 ms, not 1 s");
        g.set_rate(Some(2.0));
        g.acquire().await;
        assert_eq!(
            Instant::now() - t0,
            ms(510),
            "lowering also applies at once"
        );
    }

    /// Spawn `n` waiters in order; each records (index, completion time).
    fn spawn_waiters(
        g: &Arc<RateGate>,
        n: usize,
        t0: Instant,
    ) -> Vec<tokio::task::JoinHandle<(usize, Duration)>> {
        (0..n)
            .map(|i| {
                let g = g.clone();
                tokio::spawn(async move {
                    g.acquire().await;
                    (i, Instant::now() - t0)
                })
            })
            .collect()
    }

    #[tokio::test(start_paused = true)]
    async fn queued_waiters_follow_a_raised_rate_in_arrival_order() {
        let g = Arc::new(RateGate::new());
        g.set_rate(Some(1.0));
        let t0 = Instant::now();
        let tasks = spawn_waiters(&g, 10, t0);
        tokio::time::sleep(ms(500)).await;
        g.set_rate(Some(100.0));
        let mut done = Vec::new();
        for t in tasks {
            done.push(t.await.unwrap());
        }
        // Waiter 0 took the free slot at once; the rest are paced at the
        // new 10 ms interval from the moment of the change, not at 1 s each.
        let last = done.iter().map(|d| d.1).max().unwrap();
        assert!(
            last <= ms(500 + 10 * 10),
            "queued waiters stayed slow: {done:?}"
        );
        let times: Vec<_> = done.iter().map(|d| d.1).collect();
        assert!(
            times.windows(2).all(|w| w[0] <= w[1]),
            "arrival order broken: {done:?}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn lifting_the_rate_releases_queued_waiters_at_once() {
        let g = Arc::new(RateGate::new());
        g.set_rate(Some(1.0));
        let t0 = Instant::now();
        let tasks = spawn_waiters(&g, 10, t0);
        tokio::time::sleep(ms(500)).await;
        g.set_rate(None);
        // A fresh caller after the lift does not overtake the queue.
        g.acquire().await;
        for t in tasks {
            let (i, at) = t.await.unwrap();
            assert!(at <= ms(500), "waiter {i} still waited until {at:?}");
        }
        assert_eq!(Instant::now() - t0, ms(500));
    }

    #[tokio::test(start_paused = true)]
    async fn a_cancelled_waiter_gives_its_slot_to_the_queue() {
        let g = Arc::new(RateGate::new());
        g.set_rate(Some(1.0));
        let t0 = Instant::now();
        g.acquire().await; // slot 0
        let a = tokio::spawn({
            let g = g.clone();
            async move { g.acquire().await }
        });
        tokio::task::yield_now().await;
        let b = tokio::spawn({
            let g = g.clone();
            async move {
                g.acquire().await;
                Instant::now() - t0
            }
        });
        tokio::task::yield_now().await;
        a.abort();
        // b was second in line (2 s); with a gone it takes the 1 s slot.
        assert_eq!(b.await.unwrap(), Duration::from_secs(1));
    }
}
