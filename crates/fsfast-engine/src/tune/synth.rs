//! Synthetic worlds for controller tests (`cfg(test)` only).
//!
//! A [`Surface`] is unimodal in log-space around an optimum, with seeded
//! multiplicative log-normal noise: it drives the probe cycles. A
//! [`SynthEndpoint`] with a [`Driver`] is a closed-loop endpoint (capacity
//! with processor-sharing latency, a server rate cap, throttling above an
//! in-flight count, think time) in virtual time: it drives the composed
//! [`super::core::TunerCore`].

use super::probe::SubEpoch;
use super::rng::TuneRng;

/// A standard normal draw (Box-Muller; one value per call).
pub(super) fn gauss(rng: &mut TuneRng) -> f64 {
    let u1 = 1.0 - rng.unit(); // (0, 1]
    let u2 = rng.unit();
    (-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos()
}

/// `cost(v) = base x exp(curvature x ln(v / optimum)^2 + sigma x N(0, 1))`.
#[derive(Debug, Clone, Copy)]
pub(super) struct Surface {
    /// The value with the lowest expected cost.
    pub optimum: f64,
    /// Log-space curvature: one `ln(1.25)` step off the optimum costs
    /// `exp(curvature x 0.0498)`.
    pub curvature: f64,
    /// Standard deviation of the log-normal noise of one sub-epoch.
    pub sigma: f64,
    /// Cost at the optimum without noise.
    pub base: f64,
}

impl Surface {
    /// A surface with curvature 2 and unit base cost.
    pub fn new(optimum: f64, sigma: f64) -> Self {
        Surface {
            optimum,
            curvature: 2.0,
            sigma,
            base: 1.0,
        }
    }

    /// A flat surface: cost does not depend on the value.
    pub fn flat(sigma: f64) -> Self {
        Surface {
            optimum: 1.0,
            curvature: 0.0,
            sigma,
            base: 1.0,
        }
    }

    /// The noiseless cost.
    pub fn mean_cost(&self, value: u64) -> f64 {
        let d = (value.max(1) as f64 / self.optimum).ln();
        self.base * (self.curvature * d * d).exp()
    }

    /// One noisy cost sample.
    pub fn cost(&self, value: u64, rng: &mut TuneRng) -> f64 {
        self.mean_cost(value) * (self.sigma * gauss(rng)).exp()
    }

    /// One sub-epoch measured at `value`: not app-limited, no failures, a
    /// delivery rate that is the inverse of the (noisy) cost.
    pub fn sub_epoch(&self, value: u64, rng: &mut TuneRng) -> SubEpoch {
        let cost = self.cost(value, rng);
        SubEpoch {
            cost: Some(cost),
            delivery_rate: Some(1.0 / cost),
            app_limited: false,
            mem_fail_frac: 0.0,
            error_rate: 0.0,
            baseline_error_rate: 0.0,
        }
    }
}

// ---------------------------------------------------------------------
// A closed-loop endpoint for the scheduler and core tests (package A1a-3).
// ---------------------------------------------------------------------

use std::collections::{BTreeMap, BTreeSet};

use super::core::{Actions, TunerCore};
use super::observe::{Micros, Observation, Signal};
use crate::stats::{OpKind, PriceClass};

/// A synthetic endpoint: `clients` closed-loop clients issue requests of
/// `body` bytes, at most `limit` in flight. Latency is `rtt` while at most
/// `capacity` requests are in flight and grows in proportion beyond it
/// (processor sharing), so throughput saturates at `capacity / rtt`.
#[derive(Debug, Clone)]
pub(super) struct SynthEndpoint {
    /// Requests served at the base latency.
    pub capacity: u32,
    /// Base latency (and TTFB).
    pub rtt: Micros,
    /// Server-side request rate (requests per second) above which requests
    /// are throttled; `None`: unlimited.
    pub rate_cap: Option<f64>,
    /// In-flight count above which requests are throttled.
    pub throttle_above: Option<u32>,
    /// Pause of a client between a completion and its next request.
    pub think_time: Micros,
    /// Closed-loop clients.
    pub clients: u32,
    /// Payload of a request.
    pub body: u64,
    /// Relative uniform latency jitter.
    pub jitter: f64,
    /// Log-normal per-request latency noise (sigma of the log).
    pub sigma: f64,
}

impl SynthEndpoint {
    /// A backlogged endpoint (256 clients, no think time, no throttling).
    pub fn new(capacity: u32, rtt: Micros) -> Self {
        SynthEndpoint {
            capacity,
            rtt,
            rate_cap: None,
            throttle_above: None,
            think_time: Micros::ZERO,
            clients: 256,
            body: 1 << 20,
            jitter: 0.02,
            sigma: 0.0,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Pending {
    obs: Observation,
    client: u32,
}

/// What the driver saw the tuner do.
#[derive(Debug, Clone, Default)]
pub(super) struct DriverLog {
    pub issued: u64,
    pub completed: u64,
    pub throttled: u64,
    /// `(time, limit)` for every `set_limit`.
    pub set_limit: Vec<(Micros, u32)>,
    /// Every `set_readahead_max`.
    pub set_readahead: Vec<u64>,
    /// Every `set_rate`.
    pub set_rate: Vec<(Micros, Option<f64>)>,
    /// Every `external_growth`.
    pub external_growth: Vec<bool>,
    /// `(completion time, useful units)` of successful requests.
    pub completions: Vec<(Micros, u64)>,
    /// Every observation, when `record` is on.
    pub observations: Vec<Observation>,
}

/// Runs a [`SynthEndpoint`] against an optional [`TunerCore`] in virtual
/// time. Deterministic from its seed.
pub(super) struct Driver {
    pub ep: SynthEndpoint,
    rng: TuneRng,
    pub now: Micros,
    /// The limit the "limiter" currently enforces.
    pub limit: u32,
    /// The governor rate the "limiter" currently enforces.
    pub rate: Option<f64>,
    hold_until: Micros,
    next_slot: Micros,
    pending: BTreeMap<(Micros, u64), Pending>,
    ready: BTreeSet<(Micros, u32)>,
    seq: u64,
    tokens: f64,
    tokens_at: Micros,
    pub log: DriverLog,
    /// Keep every observation in the log.
    pub record: bool,
}

impl Driver {
    /// A driver at time zero with `limit` in force.
    pub fn new(ep: SynthEndpoint, limit: u32, seed: u64) -> Self {
        let ready = (0..ep.clients).map(|c| (Micros::ZERO, c)).collect();
        let tokens = ep.rate_cap.map_or(0.0, |r| (r * 0.2).max(1.0));
        Driver {
            ep,
            rng: TuneRng::new(seed),
            now: Micros::ZERO,
            limit: limit.max(1),
            rate: None,
            hold_until: Micros::ZERO,
            next_slot: Micros::ZERO,
            pending: BTreeMap::new(),
            ready,
            seq: 0,
            tokens,
            tokens_at: Micros::ZERO,
            log: DriverLog::default(),
            record: false,
        }
    }

    fn apply(&mut self, a: &Actions) {
        if let Some(l) = a.set_limit {
            self.limit = l.max(1);
            self.log.set_limit.push((self.now, l));
        }
        if let Some(r) = a.set_rate {
            self.rate = r;
            self.log.set_rate.push((self.now, r));
        }
        if let Some(h) = a.hold_until {
            self.hold_until = self.hold_until.max(h);
        }
        if let Some(r) = a.set_readahead_max {
            self.log.set_readahead.push(r);
        }
        if let Some(g) = a.external_growth {
            self.log.external_growth.push(g);
        }
    }

    fn server_throttles(&mut self, in_flight: u32) -> bool {
        if self.ep.throttle_above.is_some_and(|t| in_flight > t) {
            return true;
        }
        if let Some(cap) = self.ep.rate_cap {
            let burst = (cap * 0.2).max(1.0);
            let dt = self.now.saturating_sub(self.tokens_at).as_secs_f64();
            self.tokens = (self.tokens + dt * cap).min(burst);
            self.tokens_at = self.now;
            if self.tokens >= 1.0 {
                self.tokens -= 1.0;
            } else {
                return true;
            }
        }
        false
    }

    /// Run until virtual time `until`, feeding `core` (if any) and applying
    /// what it asks for.
    pub fn run(&mut self, mut core: Option<&mut TunerCore>, until: Micros) {
        loop {
            let t_done = self.pending.keys().next().map(|k| k.0);
            let t_issue = if self.pending.len() < self.limit as usize {
                self.ready
                    .iter()
                    .next()
                    .map(|&(rt, _)| rt.max(self.hold_until).max(self.next_slot))
            } else {
                None
            };
            let issue_first = match (t_issue, t_done) {
                (Some(ti), Some(td)) => ti < td,
                (Some(_), None) => true,
                _ => false,
            };
            if issue_first {
                let ti = t_issue.unwrap_or(self.now).max(self.now);
                if ti > until {
                    break;
                }
                self.now = ti;
                self.issue(core.as_deref_mut());
            } else if let Some(td) = t_done {
                if td > until {
                    break;
                }
                self.now = self.now.max(td);
                self.complete(core.as_deref_mut());
            } else {
                break;
            }
        }
        self.now = self.now.max(until);
    }

    fn issue(&mut self, core: Option<&mut TunerCore>) {
        let Some(&(rt, client)) = self.ready.iter().next() else {
            return;
        };
        self.ready.remove(&(rt, client));
        let waiter = self
            .ready
            .iter()
            .next()
            .is_some_and(|&(r, _)| r <= self.now);
        let in_flight = u32::try_from(self.pending.len()).unwrap_or(u32::MAX) + 1;
        let limit_at_issue = self.limit;
        let throttled = self.server_throttles(in_flight);
        let mut base = self.ep.rtt.0 as f64 * (1.0 + self.rng.jitter(self.ep.jitter));
        if self.ep.sigma > 0.0 {
            base *= (self.ep.sigma * gauss(&mut self.rng)).exp();
        }
        let load = (f64::from(in_flight) / f64::from(self.ep.capacity.max(1))).max(1.0);
        let lat = if throttled { base } else { base * load };
        let lat = Micros(lat.max(1.0) as u64);
        let obs = Observation {
            issued_at: self.now,
            at: self.now.saturating_add(lat),
            op: OpKind::Read,
            class: PriceClass::Get,
            ok: !throttled,
            signal: if throttled {
                Signal::Throttle
            } else {
                Signal::None
            },
            retry_after: None,
            ttfb: Some(lat),
            bytes_in: if throttled { 0 } else { self.ep.body },
            bytes_out: 0,
            in_flight_at_issue: in_flight,
            limit_at_issue,
            waiter,
        };
        self.log.issued += 1;
        if let Some(r) = self.rate.filter(|r| *r > 0.0) {
            self.next_slot = self.now.saturating_add(Micros((1e6 / r) as u64));
        }
        self.seq += 1;
        self.pending
            .insert((obs.at, self.seq), Pending { obs, client });
        if let Some(c) = core {
            let a = c.on_issue(self.now, self.limit);
            self.apply(&a);
        }
    }

    fn complete(&mut self, core: Option<&mut TunerCore>) {
        let Some((_, p)) = self.pending.pop_first() else {
            return;
        };
        self.log.completed += 1;
        if self.record {
            self.log.observations.push(p.obs);
        }
        let delay = if p.obs.ok {
            self.log.completions.push((p.obs.at, p.obs.useful_units()));
            self.ep.think_time
        } else {
            self.log.throttled += 1;
            self.ep.think_time.max(self.ep.rtt)
        };
        self.ready
            .insert((p.obs.at.saturating_add(delay), p.client));
        if let Some(c) = core {
            let a = c.observe(&p.obs, self.limit);
            self.apply(&a);
        }
    }

    /// Useful units completed in `[from, to)`.
    pub fn units_between(&self, from: Micros, to: Micros) -> u64 {
        self.log
            .completions
            .iter()
            .filter(|(t, _)| *t >= from && *t < to)
            .map(|(_, u)| u)
            .sum()
    }
}
