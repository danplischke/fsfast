//! A request-level performance model of a remote endpoint (PLAN
//! "Simulation performance model", request-level subset).
//!
//! One [`PerfModel`] stands for one host. [`PerfModel::serve`] takes the
//! payload sizes of one request and sleeps (tokio time, so it is virtual
//! under simulation) for what the endpoint would take:
//!
//! * time to first byte = `rtt + server_time * max(1, in_service / knee) *
//!   noise`, the noise being log-normal and multiplying the SERVER-TIME term
//!   only (the RTT is exact): below the knee requests do not interfere,
//!   beyond it service time queues;
//! * the body shares one bottleneck: with `n` active transfers each gets
//!   `link_rate / n`, never more than `conn_rate_cap` (processor sharing,
//!   computed exactly, not in time slices);
//! * a token bucket of `throttle_rate` requests per second (burst of a
//!   tenth of a second, at least 2) refuses the requests that find it empty
//!   with probability `throttle_prob` (HTTP 503, optionally with a
//!   `Retry-After`);
//! * with probability `timeout_prob` a request never answers and times out
//!   after [`TIMEOUT`].
//!
//! Not modelled (non-goals of A1a): byte-level network plugs, HTTP/2 shared
//! caps, validation against netem.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use futures::future::{Either, select};
use tokio::sync::Notify;
use tokio::time::Instant;

use crate::rng::SimRng;

/// How long a request that the model times out holds its caller.
pub const TIMEOUT: Duration = Duration::from_secs(10);

/// What the endpoint looks like.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PerfParams {
    /// Round trip time.
    pub rtt: Duration,
    /// Server time of one request at no load.
    pub server_time: Duration,
    /// Bottleneck rate shared by all transfers, bytes per second.
    pub link_rate: f64,
    /// Rate cap of one transfer, bytes per second.
    pub conn_rate_cap: f64,
    /// Requests in service beyond which TTFB queues.
    pub knee: usize,
    /// Requests per second above which the endpoint answers 503
    /// (`f64::INFINITY`: never).
    pub throttle_rate: f64,
    /// Probability that a request finding the bucket empty is refused.
    pub throttle_prob: f64,
    /// `Retry-After` of a refusal.
    pub retry_after: Option<Duration>,
    /// Probability that a request times out.
    pub timeout_prob: f64,
    /// Sigma of the log-normal multiplicative noise of the TTFB.
    pub noise_sigma: f64,
}

impl Default for PerfParams {
    /// 20 ms RTT, 5 ms server time, 100 MB/s link, 50 MB/s per connection,
    /// knee 64, no throttling, no timeouts, 5% noise.
    fn default() -> Self {
        PerfParams {
            rtt: Duration::from_millis(20),
            server_time: Duration::from_millis(5),
            link_rate: 100e6,
            conn_rate_cap: 50e6,
            knee: 64,
            throttle_rate: f64::INFINITY,
            throttle_prob: 1.0,
            retry_after: None,
            timeout_prob: 0.0,
            noise_sigma: 0.05,
        }
    }
}

/// How a served request ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Answered with the payload.
    Ok,
    /// Refused (503 SlowDown) after one round trip.
    Throttled {
        /// The `Retry-After` the refusal carried.
        retry_after: Option<Duration>,
    },
    /// Never answered; gave up after [`TIMEOUT`].
    Timeout,
}

/// What [`PerfModel::serve`] reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Served {
    /// Time to the first byte (to the refusal, to the timeout).
    pub ttfb: Duration,
    /// Time to the last byte.
    pub total: Duration,
    /// How it ended.
    pub result: Outcome,
}

#[derive(Debug)]
struct State {
    params: PerfParams,
    /// Requests between issue and the end of their body.
    in_service: usize,
    /// Transfers currently sharing the link.
    active: usize,
    /// Per-transfer progress in bytes since the model started: the shared
    /// clock of processor sharing (every active transfer advances at the
    /// same rate).
    progress: f64,
    progress_at: Instant,
    /// Token bucket of the throttle.
    tokens: f64,
    tokens_at: Instant,
}

impl State {
    fn rate(&self) -> f64 {
        let n = self.active.max(1) as f64;
        (self.params.link_rate / n).min(self.params.conn_rate_cap)
    }

    fn advance(&mut self, now: Instant) {
        let dt = now
            .saturating_duration_since(self.progress_at)
            .as_secs_f64();
        if self.active > 0 {
            self.progress += dt * self.rate();
        }
        self.progress_at = now;
    }

    fn burst(&self) -> f64 {
        (self.params.throttle_rate * 0.1).max(2.0)
    }

    /// Take one token; `false` when the bucket is empty.
    fn take_token(&mut self, now: Instant) -> bool {
        let r = self.params.throttle_rate;
        if !r.is_finite() {
            return true;
        }
        let dt = now.saturating_duration_since(self.tokens_at).as_secs_f64();
        self.tokens = (self.tokens + dt * r).min(self.burst());
        self.tokens_at = now;
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

/// The model of one host.
#[derive(Debug)]
pub struct PerfModel {
    state: Mutex<State>,
    /// Woken whenever the number of active transfers changes.
    changed: Notify,
    rng: SimRng,
}

/// Leaves service on drop (a cancelled `serve` must not leak load).
struct InService<'a>(&'a PerfModel);

impl Drop for InService<'_> {
    fn drop(&mut self) {
        self.0.lock().in_service -= 1;
    }
}

/// Leaves the link on drop.
struct OnLink<'a>(&'a PerfModel);

impl Drop for OnLink<'_> {
    fn drop(&mut self) {
        let mut st = self.0.lock();
        st.advance(Instant::now());
        st.active -= 1;
        drop(st);
        self.0.changed.notify_waiters();
    }
}

impl PerfModel {
    /// A model with `params`; `rng` supplies the noise and the refusals (a
    /// stream of the world, [`crate::rng::Streams`]).
    pub fn new(params: PerfParams, rng: SimRng) -> Arc<Self> {
        let now = Instant::now();
        let tokens = (params.throttle_rate * 0.1).max(2.0);
        Arc::new(PerfModel {
            state: Mutex::new(State {
                params,
                in_service: 0,
                active: 0,
                progress: 0.0,
                progress_at: now,
                tokens: if tokens.is_finite() { tokens } else { 2.0 },
                tokens_at: now,
            }),
            changed: Notify::new(),
            rng,
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The parameters now in force.
    pub fn params(&self) -> PerfParams {
        self.lock().params
    }

    /// Change the parameters; requests that start later see them, and
    /// transfers already running continue at the new rates.
    pub fn set_params(&self, p: PerfParams) {
        let mut st = self.lock();
        st.advance(Instant::now());
        st.tokens = st.tokens.min((p.throttle_rate * 0.1).max(2.0));
        st.params = p;
        drop(st);
        self.changed.notify_waiters();
    }

    /// Requests currently in service.
    pub fn in_service(&self) -> usize {
        self.lock().in_service
    }

    /// A standard normal draw (Box-Muller; two stream draws).
    fn gauss(&self) -> f64 {
        let u1 = ((self.rng.next_u64() >> 11) as f64 + 1.0) / ((1u64 << 53) as f64 + 1.0);
        let u2 = (self.rng.next_u64() >> 11) as f64 / (1u64 << 53) as f64;
        (-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos()
    }

    /// Serve one request that sends `bytes_out` and receives `bytes_in`
    /// payload bytes.
    pub async fn serve(&self, bytes_out: u64, bytes_in: u64) -> Served {
        let start = Instant::now();
        // Draws first, in a fixed order, whatever the outcome: the stream
        // position then does not depend on the load.
        let z = self.gauss();
        let refuse = self.rng.chance(self.lock().params.throttle_prob);
        let timeout = self.rng.chance(self.lock().params.timeout_prob);
        let (params, queue, token) = {
            let mut st = self.lock();
            st.in_service += 1;
            let token = st.take_token(start);
            (
                st.params,
                st.in_service as f64 / st.params.knee.max(1) as f64,
                token,
            )
        };
        let _service = InService(self);
        if !token && refuse {
            tokio::time::sleep(params.rtt).await;
            return Served {
                ttfb: params.rtt,
                total: params.rtt,
                result: Outcome::Throttled {
                    retry_after: params.retry_after,
                },
            };
        }
        if timeout {
            tokio::time::sleep(TIMEOUT).await;
            return Served {
                ttfb: TIMEOUT,
                total: TIMEOUT,
                result: Outcome::Timeout,
            };
        }
        let noise = (params.noise_sigma * z).exp();
        let ttfb = params.rtt + params.server_time.mul_f64(queue.max(1.0) * noise);
        tokio::time::sleep(ttfb).await;
        self.transfer(bytes_out.saturating_add(bytes_in)).await;
        Served {
            ttfb,
            total: start.elapsed(),
            result: Outcome::Ok,
        }
    }

    /// Move `bytes` over the shared link (processor sharing).
    async fn transfer(&self, bytes: u64) {
        if bytes == 0 {
            return;
        }
        let finish = {
            let mut st = self.lock();
            st.advance(Instant::now());
            st.active += 1;
            st.progress + bytes as f64
        };
        let _link = OnLink(self);
        self.changed.notify_waiters();
        loop {
            let (left, rate) = {
                let mut st = self.lock();
                st.advance(Instant::now());
                (finish - st.progress, st.rate())
            };
            if left <= 0.5 {
                return;
            }
            let wait =
                Duration::from_secs_f64((left / rate).min(1e6)).max(Duration::from_micros(1));
            let woken = self.changed.notified();
            tokio::pin!(woken);
            // Register before sleeping: nothing runs in between.
            woken.as_mut().enable();
            let sleep = tokio::time::sleep(wait);
            tokio::pin!(sleep);
            match select(sleep, woken).await {
                Either::Left(_) | Either::Right(_) => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quiet() -> PerfParams {
        PerfParams {
            rtt: Duration::from_millis(10),
            server_time: Duration::from_millis(10),
            link_rate: 1e6,
            conn_rate_cap: 1e6,
            knee: 4,
            noise_sigma: 0.0,
            ..PerfParams::default()
        }
    }

    fn model(p: PerfParams) -> Arc<PerfModel> {
        PerfModel::new(p, SimRng::new(7))
    }

    fn near(a: Duration, b: Duration, tol_ms: u64) -> bool {
        a.abs_diff(b) <= Duration::from_millis(tol_ms)
    }

    #[tokio::test(start_paused = true)]
    async fn ttfb_is_rtt_plus_server_time_below_the_knee() {
        let m = model(quiet());
        let s = m.serve(0, 0).await;
        assert_eq!(s.result, Outcome::Ok);
        assert_eq!(s.ttfb, Duration::from_millis(20));
        assert_eq!(s.total, Duration::from_millis(20));
        // Three concurrent requests are still below the knee of 4.
        let (a, b, c) = futures::join!(m.serve(0, 0), m.serve(0, 0), m.serve(0, 0));
        for s in [a, b, c] {
            assert_eq!(s.ttfb, Duration::from_millis(20));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn ttfb_queues_beyond_the_knee() {
        let m = model(quiet());
        let rs = futures::future::join_all((0..8).map(|_| m.serve(0, 0))).await;
        // Eight in service at a knee of 4: server time doubles.
        let worst = rs.iter().map(|s| s.ttfb).max().unwrap();
        assert!(near(worst, Duration::from_millis(30), 1), "{worst:?}");
        let best = rs.iter().map(|s| s.ttfb).min().unwrap();
        assert!(best >= Duration::from_millis(20));
    }

    #[tokio::test(start_paused = true)]
    async fn transfers_share_the_link_fifo() {
        let m = model(quiet());
        // 1 MB alone on a 1 MB/s link: 1 s of body.
        let alone = m.serve(0, 1_000_000).await;
        assert!(
            near(alone.total, Duration::from_millis(1020), 2),
            "{alone:?}"
        );
        // Two at once share the rate: both take about 2 s.
        let (a, b) = futures::join!(m.serve(0, 1_000_000), m.serve(0, 1_000_000));
        for s in [a, b] {
            assert!(near(s.total, Duration::from_millis(2020), 5), "{s:?}");
        }
        // A short one joining a long one at 0.54 s (its 520 ms sleep plus the
        // 20 ms time to first byte; the long one began its body at 20 ms and
        // has moved 0.52 MB): both run at half rate until the long one ends 0.96 s
        // later, then the short one has 0.02 MB left at full rate.
        let (long, short) = futures::join!(m.serve(0, 1_000_000), async {
            tokio::time::sleep(Duration::from_millis(520)).await;
            m.serve(0, 500_000).await
        });
        assert!(
            near(short.total, Duration::from_millis(1000), 5),
            "{short:?}"
        );
        assert!(near(long.total, Duration::from_millis(1500), 5), "{long:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn connection_cap_limits_a_single_transfer() {
        let m = model(PerfParams {
            link_rate: 10e6,
            conn_rate_cap: 1e6,
            ..quiet()
        });
        let s = m.serve(0, 1_000_000).await;
        assert!(near(s.total, Duration::from_millis(1020), 2), "{s:?}");
        // Ten transfers each get the cap (10 MB/s / 10).
        let rs = futures::future::join_all((0..10).map(|_| m.serve(0, 1_000_000))).await;
        for s in rs {
            assert!(s.total <= Duration::from_millis(1100), "{s:?}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn throttle_only_above_capacity() {
        let m = model(PerfParams {
            throttle_rate: 100.0,
            retry_after: Some(Duration::from_secs(1)),
            ..quiet()
        });
        // 50 requests per second: under the rate, never refused.
        for _ in 0..200 {
            let s = m.serve(0, 0).await;
            assert_eq!(s.result, Outcome::Ok);
            tokio::time::sleep(Duration::from_millis(0)).await;
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // A burst far beyond the bucket is refused, and says so.
        let rs = futures::future::join_all((0..100).map(|_| m.serve(0, 0))).await;
        let refused: Vec<_> = rs
            .iter()
            .filter(|s| matches!(s.result, Outcome::Throttled { .. }))
            .collect();
        assert!(refused.len() >= 80, "{} refused", refused.len());
        assert!(refused.iter().all(|s| s.result
            == Outcome::Throttled {
                retry_after: Some(Duration::from_secs(1))
            }));
    }

    #[tokio::test(start_paused = true)]
    async fn params_step_takes_effect_for_new_requests() {
        let m = model(quiet());
        assert_eq!(m.serve(0, 0).await.ttfb, Duration::from_millis(20));
        m.set_params(PerfParams {
            rtt: Duration::from_millis(50),
            ..quiet()
        });
        assert_eq!(m.serve(0, 0).await.ttfb, Duration::from_millis(60));
    }

    #[tokio::test(start_paused = true)]
    async fn same_seed_same_timings() {
        async fn run(seed: u64) -> Vec<Served> {
            let p = PerfParams {
                noise_sigma: 0.3,
                timeout_prob: 0.05,
                throttle_rate: 50.0,
                ..quiet()
            };
            let m = PerfModel::new(p, SimRng::new(seed));
            futures::future::join_all((0..40).map(|i| {
                let m = m.clone();
                async move { m.serve(i * 1000, i * 5000).await }
            }))
            .await
        }
        assert_eq!(run(1).await, run(1).await);
        assert_ne!(run(1).await, run(2).await);
    }
}
