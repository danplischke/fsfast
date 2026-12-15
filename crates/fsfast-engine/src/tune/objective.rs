//! The objective: cost in seconds, price classes, the request bound R_max
//! and the probe ledger (PLAN §4.9 "Objective", owner decision 10).
//!
//! The cost of an epoch is `t + sum(lambda_class * n_class) + lambda_e * F
//! (+ w_l * p99)`, divided by the useful units the epoch moved, so epochs of
//! different sizes compare. `lambda_class = price / V * 3600` converts a
//! price into seconds through the value of time `V` (currency per hour).

use super::observe::Micros;
use crate::stats::PriceClass;

/// Fraction of requests the tuner may spend on probes (safety rule 4).
pub const PROBE_BUDGET: f64 = 0.02;

/// A named objective preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preset {
    /// Value of time 10 per hour, request slack 3%.
    Balanced,
    /// Value of time 1000 per hour, request slack 25%.
    Throughput,
    /// Value of time 0.5 per hour, no request slack.
    Cost,
    /// Value of time 10 per hour, slack 10%, p99 TTFB weight 1.
    Latency,
}

/// Request prices of one provider and its egress price.
///
/// The built-in tables are **estimates** of public standard-tier list
/// prices (decision D-11) and need an owner review before anything wires
/// them; the transport uses [`PriceTable::ZERO`] unless the objective
/// dict supplies prices.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PriceTable {
    /// Price of one GET-class request.
    pub get: f64,
    /// Price of one PUT-class request.
    pub put: f64,
    /// Price of one egress byte.
    pub egress_per_byte: f64,
}

impl PriceTable {
    /// Everything free: cost reduces to time per unit.
    pub const ZERO: PriceTable = PriceTable {
        get: 0.0,
        put: 0.0,
        egress_per_byte: 0.0,
    };

    /// Estimated standard-tier prices for an fsspec protocol name; every
    /// protocol that is not an S3, GCS or Azure alias is free.
    ///
    /// All numbers are estimates: S3 GET 0.0004 per 1000 and PUT class 12.5
    /// times that (0.005 per 1000), egress 0.09 per GB; GCS class B/A
    /// operations at the same 0.0004/0.005 per 1000, egress 0.12 per GB;
    /// Azure hot-tier read 0.005 and write 0.065 per 10 000, egress 0.087
    /// per GB.
    pub fn for_protocol(protocol: &str) -> PriceTable {
        match protocol {
            "s3" | "s3a" => PriceTable {
                get: 0.0004 / 1000.0,
                put: 0.005 / 1000.0,
                egress_per_byte: 0.09 / 1e9,
            },
            "gcs" | "gs" => PriceTable {
                get: 0.0004 / 1000.0,
                put: 0.005 / 1000.0,
                egress_per_byte: 0.12 / 1e9,
            },
            "abfs" | "abfss" | "az" => PriceTable {
                get: 0.005 / 10_000.0,
                put: 0.065 / 10_000.0,
                egress_per_byte: 0.087 / 1e9,
            },
            _ => PriceTable::ZERO,
        }
    }

    fn price(&self, class: PriceClass) -> f64 {
        match class {
            PriceClass::Get => self.get,
            PriceClass::Put => self.put,
            PriceClass::Free => 0.0,
        }
    }
}

/// What the tuner minimises and how much extra work it may do.
#[derive(Debug, Clone, PartialEq)]
pub struct Objective {
    /// The preset this was built from, if any.
    pub preset: Option<Preset>,
    /// Value of time, currency per hour.
    pub value_of_time: f64,
    /// Request slack on top of the probe budget: R_max is the default plan
    /// times `1 + PROBE_BUDGET + slack`.
    pub slack: f64,
    /// Weight of the p99 TTFB term (seconds per second of p99).
    pub latency_weight: f64,
    /// Whether egress bytes cost money (default off).
    pub egress_billed: bool,
    /// Request and egress prices.
    pub prices: PriceTable,
}

impl Objective {
    /// The objective of a preset, with zero prices and egress not billed.
    pub fn preset(p: Preset) -> Objective {
        let (v, slack, w) = match p {
            Preset::Balanced => (10.0, 0.03, 0.0),
            Preset::Throughput => (1000.0, 0.25, 0.0),
            Preset::Cost => (0.5, 0.0, 0.0),
            Preset::Latency => (10.0, 0.10, 1.0),
        };
        Objective {
            preset: Some(p),
            value_of_time: v,
            slack,
            latency_weight: w,
            egress_billed: false,
            prices: PriceTable::ZERO,
        }
    }

    fn valid(&self) -> bool {
        self.value_of_time.is_finite() && self.value_of_time > 0.0
    }

    /// Seconds of time one request of `class` is worth. Zero when the value
    /// of time is not a positive finite number ([`Objective::cost`] is
    /// `None` then).
    pub fn lambda(&self, class: PriceClass) -> f64 {
        if !self.valid() {
            return 0.0;
        }
        self.prices.price(class) / self.value_of_time * 3600.0
    }

    /// Seconds of time one egress byte is worth (zero unless billed).
    pub fn lambda_egress(&self) -> f64 {
        if self.egress_billed && self.valid() {
            self.prices.egress_per_byte / self.value_of_time * 3600.0
        } else {
            0.0
        }
    }

    /// The request bound of this objective.
    pub fn request_bound(&self) -> RequestBound {
        RequestBound { slack: self.slack }
    }

    /// Cost per useful unit of an epoch; `None` when the epoch moved no
    /// useful units or took no backlogged time.
    pub fn cost(&self, e: &EpochCost) -> Option<f64> {
        if !self.valid()
            || e.useful_units == 0
            || !e.backlogged_secs.is_finite()
            || e.backlogged_secs <= 0.0
        {
            return None;
        }
        let mut total = e.backlogged_secs;
        for class in PriceClass::ALL {
            total += self.lambda(class) * e.requests[class as usize] as f64;
        }
        total += self.lambda_egress() * e.fetched_bytes as f64;
        // The p99 term is added to the epoch total and so divided by the
        // epoch's useful units like the rest: its weight depends on how much
        // the epoch moved (a known A1a limitation, see the status doc), and
        // with the 64-sample reservoir the "p99" is the sample maximum.
        if let Some(p99) = e.p99_ttfb_secs {
            total += self.latency_weight * p99;
        }
        let c = total / e.useful_units as f64;
        c.is_finite().then_some(c)
    }
}

impl Default for Objective {
    fn default() -> Self {
        Objective::preset(Preset::Balanced)
    }
}

/// What one epoch (or a merge of epochs) cost, before pricing.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct EpochCost {
    /// Useful units moved (see `Observation::useful_units`).
    pub useful_units: u64,
    /// Seconds the endpoint was backlogged.
    pub backlogged_secs: f64,
    /// Requests by price class (index `PriceClass as usize`).
    pub requests: [u64; PriceClass::COUNT],
    /// Bytes fetched over the wire (billed egress).
    pub fetched_bytes: u64,
    /// Payload bytes of the successful requests (the reader-level "bytes
    /// the application asked for" signal is not available at this layer, so
    /// `fetched_bytes / useful_bytes` is about 1 here).
    pub useful_bytes: u64,
    /// p99 TTFB, when measured.
    pub p99_ttfb_secs: Option<f64>,
}

impl EpochCost {
    /// Add `other` into `self`. The p99 of a merge is the larger one.
    pub fn merge(&mut self, other: &EpochCost) {
        self.useful_units += other.useful_units;
        self.backlogged_secs += other.backlogged_secs;
        for (a, b) in self.requests.iter_mut().zip(other.requests) {
            *a += b;
        }
        self.fetched_bytes += other.fetched_bytes;
        self.useful_bytes += other.useful_bytes;
        self.p99_ttfb_secs = match (self.p99_ttfb_secs, other.p99_ttfb_secs) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
    }

    /// Total requests over all classes.
    pub fn total_requests(&self) -> u64 {
        self.requests.iter().sum()
    }
}

/// `ln(a / b)`: the log cost ratio paired tests are made of. Both costs
/// must be positive and finite; anything else gives a non-finite result,
/// which `Sprt::push` ignores.
pub fn log_ratio(a: f64, b: f64) -> f64 {
    (a / b).ln()
}

/// The request bound R_max (PLAN safety rule 4).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RequestBound {
    /// Slack on top of the probe budget.
    pub slack: f64,
}

impl RequestBound {
    /// `ceil(default_plan * (1 + PROBE_BUDGET + slack))`, computed in
    /// parts per million so 1000 requests at 3% slack give exactly 1050.
    pub fn r_max(&self, default_plan: u64) -> u64 {
        let ppm = ((PROBE_BUDGET + self.slack.max(0.0)) * 1e6).round() as u128;
        let extra = (u128::from(default_plan) * ppm).div_ceil(1_000_000);
        default_plan.saturating_add(u64::try_from(extra).unwrap_or(u64::MAX))
    }

    /// Whether `requests` stay within R_max of `default_plan`.
    pub fn allows(&self, requests: u64, default_plan: u64) -> bool {
        requests <= self.r_max(default_plan)
    }
}

const LEDGER_BUCKETS: usize = 10;
const MINUTE: u64 = 60_000_000;

#[derive(Debug, Clone, Copy, Default)]
struct LedgerBucket {
    minute: u64,
    live: bool,
    requests: u64,
    spent: u64,
}

/// Probe accounting: at most 2% of the requests of any ten minutes may be
/// probes (safety rule 4), in ten one-minute buckets.
#[derive(Debug, Clone, Default)]
pub struct ProbeLedger {
    buckets: [LedgerBucket; LEDGER_BUCKETS],
    total_spent: u64,
}

impl ProbeLedger {
    /// An empty ledger.
    pub fn new() -> Self {
        Self::default()
    }

    fn bucket(&mut self, at: Micros) -> &mut LedgerBucket {
        let minute = at.0 / MINUTE;
        let b = &mut self.buckets[(minute % LEDGER_BUCKETS as u64) as usize];
        if !b.live || b.minute != minute {
            *b = LedgerBucket {
                minute,
                live: true,
                requests: 0,
                spent: 0,
            };
        }
        b
    }

    /// Requests and probes of the minutes `lo..=now` still in the ledger.
    fn window(&self, lo: u64, now: u64) -> (u64, u64) {
        let (mut req, mut spent) = (0, 0);
        for b in &self.buckets {
            if b.live && b.minute >= lo && b.minute <= now {
                req += b.requests;
                spent += b.spent;
            }
        }
        (req, spent)
    }

    /// Count `n` requests (probes included) issued at `at`.
    pub fn note_requests(&mut self, at: Micros, n: u64) {
        let b = self.bucket(at);
        b.requests = b.requests.saturating_add(n);
    }

    /// Whether `n` more probe requests at `at` keep probes within 2% of the
    /// requests of **every** ten-minute window that contains `at`, counting
    /// only what has been seen so far in it. A burst of requests long ago
    /// therefore cannot fund probes in a later window with few requests, so
    /// in the end no ten-minute window holds more than 2% probes.
    pub fn can_spend(&self, at: Micros, n: u64) -> bool {
        let now = at.0 / MINUTE;
        (now.saturating_sub(LEDGER_BUCKETS as u64 - 1)..=now).all(|lo| {
            let (req, spent) = self.window(lo, now);
            // after / req <= 2%  <=>  after * 50 <= req
            (u128::from(spent) + u128::from(n)) * 50 <= u128::from(req)
        })
    }

    /// Record `n` probe requests at `at` if they fit; returns whether they
    /// did. The caller counts them in [`ProbeLedger::note_requests`] like
    /// any other request.
    pub fn spend(&mut self, at: Micros, n: u64) -> bool {
        if !self.can_spend(at, n) {
            return false;
        }
        let b = self.bucket(at);
        b.spent += n;
        self.total_spent += n;
        true
    }

    /// Probe requests granted so far.
    pub fn spent(&self) -> u64 {
        self.total_spent
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn cost(units: u64, secs: f64) -> EpochCost {
        EpochCost {
            useful_units: units,
            backlogged_secs: secs,
            ..EpochCost::default()
        }
    }

    #[test]
    fn presets_match_decision_10() {
        let b = Objective::preset(Preset::Balanced);
        assert_eq!((b.value_of_time, b.slack), (10.0, 0.03));
        assert_eq!(b.request_bound().r_max(1000), 1050);
        assert_eq!(Objective::preset(Preset::Cost).value_of_time, 0.5);
        assert_eq!(Objective::preset(Preset::Throughput).value_of_time, 1000.0);
        let l = Objective::preset(Preset::Latency);
        assert_eq!(
            (l.value_of_time, l.slack, l.latency_weight),
            (10.0, 0.10, 1.0)
        );
        assert_eq!(Objective::preset(Preset::Cost).slack, 0.0);
        assert_eq!(Objective::preset(Preset::Throughput).slack, 0.25);
        assert!(!b.egress_billed);
        assert_eq!(b.prices, PriceTable::ZERO);
    }

    #[test]
    fn lambda_is_price_over_value_of_time() {
        let mut o = Objective::preset(Preset::Balanced);
        o.prices = PriceTable {
            get: 0.001,
            put: 0.01,
            egress_per_byte: 0.0,
        };
        // price / V * 3600 = 0.001 / 10 * 3600 = 0.36 s.
        assert!((o.lambda(PriceClass::Get) - 0.36).abs() < 1e-12);
        assert!((o.lambda(PriceClass::Put) - 3.6).abs() < 1e-12);
        assert_eq!(o.lambda(PriceClass::Free), 0.0);
        o.value_of_time = 20.0;
        assert!((o.lambda(PriceClass::Get) - 0.18).abs() < 1e-12);
    }

    #[test]
    fn put_class_costs_12_5x_get_on_s3() {
        let t = PriceTable::for_protocol("s3");
        assert!(t.get > 0.0);
        assert!((t.put / t.get - 12.5).abs() < 1e-9);
        assert!(PriceTable::for_protocol("gcs").get > 0.0);
        assert!(PriceTable::for_protocol("abfs").put > 0.0);
        for p in ["file", "memory", "smb", "sftp", "http", "https", ""] {
            assert_eq!(PriceTable::for_protocol(p), PriceTable::ZERO, "{p}");
        }
    }

    #[test]
    fn zero_prices_reduce_cost_to_time_per_unit() {
        let o = Objective::preset(Preset::Balanced);
        let mut e = cost(1 << 20, 2.0);
        e.requests = [100, 50, 3];
        e.fetched_bytes = 123;
        assert_eq!(o.cost(&e), Some(2.0 / (1 << 20) as f64));
    }

    #[test]
    fn egress_term_only_when_billed() {
        let mut o = Objective::preset(Preset::Balanced);
        o.prices = PriceTable {
            get: 0.0,
            put: 0.0,
            egress_per_byte: 0.09 / 1e9,
        };
        let mut e = cost(1000, 1.0);
        e.fetched_bytes = 1_000_000_000;
        assert_eq!(o.cost(&e), Some(1.0 / 1000.0));
        o.egress_billed = true;
        // 0.09 / 10 * 3600 = 32.4 s for 1 GB.
        let want = (1.0 + 32.4) / 1000.0;
        assert!((o.cost(&e).unwrap() - want).abs() < 1e-12);
    }

    #[test]
    fn latency_weight_adds_p99() {
        let mut e = cost(1000, 1.0);
        let none = Objective::preset(Preset::Latency).cost(&e).unwrap();
        e.p99_ttfb_secs = Some(0.5);
        let with = Objective::preset(Preset::Latency).cost(&e).unwrap();
        assert!((with - none - 0.5 / 1000.0).abs() < 1e-15);
        let balanced = Objective::preset(Preset::Balanced).cost(&e).unwrap();
        assert!((balanced - none).abs() < 1e-15, "weight 0 ignores p99");
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(crate::proptest_cases(256)))]

        #[test]
        fn log_ratio_is_antisymmetric(a in 1e-9f64..1e9, b in 1e-9f64..1e9) {
            prop_assert!((log_ratio(a, b) + log_ratio(b, a)).abs() < 1e-9);
            prop_assert_eq!(log_ratio(a, a), 0.0);
        }

        #[test]
        fn probe_ledger_caps_at_two_percent_of_any_ten_minutes(
            steps in proptest::collection::vec((0u64..90_000_000, 0u64..400, 0u64..40), 1..120),
        ) {
            let mut ledger = ProbeLedger::new();
            let mut at = 0u64;
            // Model: requests and probes per minute.
            let mut req = std::collections::BTreeMap::<u64, u64>::new();
            let mut spent = std::collections::BTreeMap::<u64, u64>::new();
            for (dt, n_req, n_probe) in steps {
                at += dt;
                let t = Micros(at);
                let m = at / MINUTE;
                ledger.note_requests(t, n_req);
                *req.entry(m).or_default() += n_req;
                if ledger.spend(t, n_probe) {
                    *spent.entry(m).or_default() += n_probe;
                    // Every ten-minute window that ends at or after this
                    // grant holds at most 2% probes of the requests seen so
                    // far in it.
                    for lo in m.saturating_sub(9)..=m {
                        let r: u64 = req.range(lo..=m).map(|(_, v)| v).sum();
                        let s: u64 = spent.range(lo..=m).map(|(_, v)| v).sum();
                        prop_assert!(s * 50 <= r, "window {lo}..={m}: spent {s} of {r}");
                    }
                }
            }
            // And at the end, in every ten-minute window.
            let last = req.keys().next_back().copied().unwrap_or(0);
            for lo in 0..=last {
                let r: u64 = req.range(lo..lo + 10).map(|(_, v)| v).sum();
                let s: u64 = spent.range(lo..lo + 10).map(|(_, v)| v).sum();
                prop_assert!(s * 50 <= r, "window {lo}: spent {s} of {r}");
            }
            prop_assert_eq!(ledger.spent(), spent.values().sum::<u64>());
        }
    }

    #[test]
    fn invalid_value_of_time_or_non_finite_totals_give_no_cost() {
        let e = cost(1000, 1.0);
        for v in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            let mut o = Objective::preset(Preset::Balanced);
            o.value_of_time = v;
            assert_eq!(o.cost(&e), None, "V = {v}");
            assert_eq!(o.lambda(PriceClass::Get), 0.0);
            assert_eq!(o.lambda_egress(), 0.0);
        }
        let o = Objective::default();
        assert_eq!(o.cost(&cost(1000, f64::INFINITY)), None);
        assert_eq!(o.cost(&cost(1000, f64::NAN)), None);
    }

    #[test]
    fn probe_ledger_burst_cannot_fund_probes_in_idle_minutes() {
        let mut l = ProbeLedger::new();
        l.note_requests(Micros(0), 10_000);
        assert!(l.can_spend(Micros(0), 200));
        // Nine minutes later no request has been seen since: the burst
        // cannot fund probes into a window that holds almost no requests.
        assert!(!l.can_spend(Micros(9 * MINUTE), 1));
        l.note_requests(Micros(9 * MINUTE), 50);
        assert!(l.can_spend(Micros(9 * MINUTE), 1));
        assert!(!l.can_spend(Micros(9 * MINUTE), 2));
    }

    #[test]
    fn cost_is_none_without_useful_units() {
        let o = Objective::default();
        assert_eq!(o.cost(&cost(0, 1.0)), None);
        assert_eq!(o.cost(&cost(100, 0.0)), None);
        assert!(o.cost(&cost(100, 0.1)).is_some());
    }

    #[test]
    fn epoch_cost_merge_adds() {
        let mut a = cost(10, 1.0);
        a.requests = [1, 2, 3];
        a.p99_ttfb_secs = Some(0.1);
        let mut b = cost(5, 0.5);
        b.requests = [1, 1, 1];
        b.fetched_bytes = 7;
        b.p99_ttfb_secs = Some(0.3);
        a.merge(&b);
        assert_eq!(a.useful_units, 15);
        assert_eq!(a.backlogged_secs, 1.5);
        assert_eq!(a.requests, [2, 3, 4]);
        assert_eq!(a.total_requests(), 9);
        assert_eq!(a.fetched_bytes, 7);
        assert_eq!(a.p99_ttfb_secs, Some(0.3));
    }

    #[test]
    fn r_max_rounds_up_and_allows() {
        let b = RequestBound { slack: 0.03 };
        assert_eq!(b.r_max(1000), 1050);
        assert_eq!(b.r_max(0), 0);
        // 7 * 0.05 = 0.35 rounds up to one extra request.
        assert_eq!(b.r_max(7), 8);
        assert_eq!(b.r_max(1), 2);
        assert!(b.allows(1050, 1000));
        assert!(!b.allows(1051, 1000));
        assert_eq!(RequestBound { slack: 0.0 }.r_max(100), 102);
        assert_eq!(RequestBound { slack: 0.25 }.r_max(100), 127);
    }
}
