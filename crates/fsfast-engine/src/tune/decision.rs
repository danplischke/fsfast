//! Why a controller did what it did: the [`Reason`] every decision carries,
//! the [`Decision`] record and the bounded [`DecisionLog`] (PLAN §4.9
//! "Observability", ADR-0004 trace).

use std::collections::VecDeque;

use super::estimate::EstimatorSnapshot;
use super::observe::Micros;
use super::pins::Knob;

/// The reason behind a controller decision. The `as_str` names are the
/// stable labels used in `stats()` and the trace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Reason {
    /// STARTUP doubling.
    Startup,
    /// Gradient (TTFB) control of the limit.
    Gradient,
    /// Floor re-measurement started: the limit is halved.
    ProbeRtt,
    /// Floor re-measurement ended: the limit is restored.
    ProbeRttEnd,
    /// A throttle or timeout cut the rate.
    Throttle,
    /// The rate recovers after a cut.
    Recovery,
    /// A `Retry-After` hold.
    RetryAfter,
    /// A closed-form target (readahead).
    Formula,
    /// A probe above the current value won.
    ProbeUp,
    /// A probe below the current value won.
    ProbeDown,
    /// A probe was undone.
    ProbeRevert,
    /// A buffer budget failure stopped raising the knob.
    MemoryPressure,
    /// The oscillation detector froze the knob.
    Freeze,
    /// A freeze ended.
    Unfreeze,
    /// The endpoint fell back to a safe configuration.
    Fallback,
    /// The regret guard returned to the defaults.
    RegretRevert,
    /// A regret-guard control round switched the configuration.
    Control,
    /// A control round was judged and the tuned value lost (not a move).
    ControlFail,
    /// The knob is pinned by the user.
    Pinned,
    /// The epoch was app-limited: nothing to learn.
    AppLimited,
    /// Not enough samples to decide.
    NoSamples,
}

impl Reason {
    /// Whether a decision with this reason is logged at WARN level: the
    /// tuner gave up on something (a freeze, a fallback, a regret revert).
    pub fn is_warn(self) -> bool {
        matches!(
            self,
            Reason::Freeze | Reason::Fallback | Reason::RegretRevert
        )
    }

    /// Every variant, in declaration order.
    pub const ALL: [Reason; 21] = [
        Reason::Startup,
        Reason::Gradient,
        Reason::ProbeRtt,
        Reason::ProbeRttEnd,
        Reason::Throttle,
        Reason::Recovery,
        Reason::RetryAfter,
        Reason::Formula,
        Reason::ProbeUp,
        Reason::ProbeDown,
        Reason::ProbeRevert,
        Reason::MemoryPressure,
        Reason::Freeze,
        Reason::Unfreeze,
        Reason::Fallback,
        Reason::RegretRevert,
        Reason::Control,
        Reason::ControlFail,
        Reason::Pinned,
        Reason::AppLimited,
        Reason::NoSamples,
    ];

    /// The snake_case label.
    pub fn as_str(self) -> &'static str {
        match self {
            Reason::Startup => "startup",
            Reason::Gradient => "gradient",
            Reason::ProbeRtt => "probe_rtt",
            Reason::ProbeRttEnd => "probe_rtt_end",
            Reason::Throttle => "throttle",
            Reason::Recovery => "recovery",
            Reason::RetryAfter => "retry_after",
            Reason::Formula => "formula",
            Reason::ProbeUp => "probe_up",
            Reason::ProbeDown => "probe_down",
            Reason::ProbeRevert => "probe_revert",
            Reason::MemoryPressure => "memory_pressure",
            Reason::Freeze => "freeze",
            Reason::Unfreeze => "unfreeze",
            Reason::Fallback => "fallback",
            Reason::RegretRevert => "regret_revert",
            Reason::Control => "control",
            Reason::ControlFail => "control_fail",
            Reason::Pinned => "pinned",
            Reason::AppLimited => "app_limited",
            Reason::NoSamples => "no_samples",
        }
    }
}

/// Decisions kept in the ring.
pub const LOG_CAPACITY: usize = 1024;

/// One change (or deliberate non-change) of a knob, with everything needed
/// to explain it afterwards (PLAN "Observability").
#[derive(Debug, Clone, PartialEq)]
pub struct Decision {
    /// Sequence number, from 0, over every decision the tuner ever made.
    pub seq: u64,
    /// When, on the tuner clock.
    pub at: Micros,
    /// The knob. The governor's rate is [`Knob::RequestRate`], in
    /// milli-requests per second (`0` = unlimited).
    pub knob: Knob,
    /// The value before.
    pub from: u64,
    /// The value after.
    pub to: u64,
    /// Why.
    pub reason: Reason,
    /// The test statistic behind it (SPRT log likelihood ratio), if any.
    pub stat: Option<f64>,
    /// The log cost ratio behind it, if any.
    pub log_ratio: Option<f64>,
    /// The estimators at the time.
    pub est: EstimatorSnapshot,
    /// The tuner's seed.
    pub seed: u64,
}

impl Decision {
    /// Whether this decision is logged at WARN level.
    pub fn is_warn(&self) -> bool {
        self.reason.is_warn()
    }
}

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// FNV-1a over a stream of integers, floats (by bits) and strings.
#[derive(Debug, Clone, Copy)]
pub struct Fnv(u64);

impl Default for Fnv {
    fn default() -> Self {
        Fnv(FNV_OFFSET)
    }
}

impl Fnv {
    /// A fresh hash.
    pub fn new() -> Self {
        Fnv::default()
    }

    /// Fold in raw bytes.
    pub fn bytes(&mut self, b: &[u8]) {
        for &x in b {
            self.0 ^= u64::from(x);
            self.0 = self.0.wrapping_mul(FNV_PRIME);
        }
    }

    /// Fold in a `u64` (little endian).
    pub fn u64(&mut self, v: u64) {
        self.bytes(&v.to_le_bytes());
    }

    /// Fold in a float by its bits.
    pub fn f64(&mut self, v: f64) {
        self.u64(v.to_bits());
    }

    /// Fold in an optional float (a tag, then the bits).
    pub fn opt_f64(&mut self, v: Option<f64>) {
        match v {
            Some(x) => {
                self.u64(1);
                self.f64(x);
            }
            None => self.u64(0),
        }
    }

    /// Fold in an optional integer.
    pub fn opt_u64(&mut self, v: Option<u64>) {
        match v {
            Some(x) => {
                self.u64(1);
                self.u64(x);
            }
            None => self.u64(0),
        }
    }

    /// Fold in a string (length first, so concatenations differ).
    pub fn str(&mut self, s: &str) {
        self.u64(s.len() as u64);
        self.bytes(s.as_bytes());
    }

    /// The hash so far.
    pub fn finish(&self) -> u64 {
        self.0
    }
}

/// Fold every field of an estimator snapshot into `h`.
pub fn hash_estimators(h: &mut Fnv, e: &EstimatorSnapshot) {
    h.opt_f64(e.btlbw);
    h.opt_f64(e.rtprop);
    h.opt_u64(e.rtprop_age.map(|m| m.0));
    h.opt_f64(e.r1);
    h.opt_u64(e.r1_age.map(|m| m.0));
    h.u64(u64::from(e.r1_confident));
    h.f64(e.error_rate);
    h.f64(e.throttle_rate);
    h.f64(e.other_error_rate);
    h.f64(e.app_limited_fraction);
}

fn hash_decision(h: &mut Fnv, d: &Decision) {
    h.u64(d.seq);
    h.u64(d.at.0);
    h.str(d.knob.name());
    h.u64(d.from);
    h.u64(d.to);
    h.str(d.reason.as_str());
    h.opt_f64(d.stat);
    h.opt_f64(d.log_ratio);
    hash_estimators(h, &d.est);
    h.u64(d.seed);
}

/// The last [`LOG_CAPACITY`] decisions plus a running hash over all of them.
#[derive(Debug, Clone)]
pub struct DecisionLog {
    ring: VecDeque<Decision>,
    total: u64,
    hash: Fnv,
}

impl Default for DecisionLog {
    fn default() -> Self {
        DecisionLog::new()
    }
}

impl DecisionLog {
    /// An empty log.
    pub fn new() -> Self {
        DecisionLog {
            ring: VecDeque::with_capacity(LOG_CAPACITY),
            total: 0,
            hash: Fnv::new(),
        }
    }

    /// Append a decision, dropping the oldest beyond [`LOG_CAPACITY`].
    pub fn push(&mut self, d: Decision) {
        hash_decision(&mut self.hash, &d);
        if self.ring.len() == LOG_CAPACITY {
            self.ring.pop_front();
        }
        self.ring.push_back(d);
        self.total += 1;
    }

    /// Decisions ever pushed (not only the retained ones).
    pub fn total(&self) -> u64 {
        self.total
    }

    /// Decisions currently retained.
    pub fn len(&self) -> usize {
        self.ring.len()
    }

    /// Whether nothing was ever logged.
    pub fn is_empty(&self) -> bool {
        self.ring.is_empty()
    }

    /// The retained decisions, oldest first.
    pub fn iter(&self) -> impl Iterator<Item = &Decision> {
        self.ring.iter()
    }

    /// FNV-1a over every field of every decision ever pushed (floats by
    /// bits) and the total count: equal iff the decision streams are equal.
    pub fn fold_hash(&self) -> u64 {
        let mut h = self.hash;
        h.u64(self.total);
        h.finish()
    }
}
#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    fn est() -> EstimatorSnapshot {
        EstimatorSnapshot {
            btlbw: Some(1.0),
            rtprop: Some(0.05),
            rtprop_age: Some(Micros(7)),
            r1: None,
            r1_age: None,
            r1_confident: false,
            error_rate: 0.0,
            throttle_rate: 0.0,
            other_error_rate: 0.0,
            app_limited_fraction: 0.5,
        }
    }

    fn dec(seq: u64) -> Decision {
        Decision {
            seq,
            at: Micros(1000 + seq),
            knob: Knob::EndpointConcurrency,
            from: 4,
            to: 8,
            reason: Reason::Startup,
            stat: Some(1.5),
            log_ratio: Some(-0.1),
            est: est(),
            seed: 9,
        }
    }

    #[test]
    fn ring_keeps_the_last_capacity_and_counts_all() {
        let total = (LOG_CAPACITY * 4) as u64;
        let mut log = DecisionLog::new();
        assert!(log.is_empty());
        for i in 0..total {
            log.push(dec(i));
        }
        assert_eq!(log.total(), total);
        assert_eq!(log.len(), LOG_CAPACITY);
        let seqs: Vec<u64> = log.iter().map(|d| d.seq).collect();
        assert_eq!(seqs.first(), Some(&(total - LOG_CAPACITY as u64)));
        assert_eq!(seqs.last(), Some(&(total - 1)));
        // The hash covers dropped decisions too.
        let mut other = DecisionLog::new();
        for i in 1..total {
            other.push(dec(i));
        }
        assert_ne!(log.fold_hash(), other.fold_hash());
    }

    #[test]
    fn fold_hash_changes_with_any_field() {
        let hash_of = |d: Decision| {
            let mut l = DecisionLog::new();
            l.push(d);
            l.fold_hash()
        };
        let base = hash_of(dec(0));
        assert_eq!(base, hash_of(dec(0)));
        type Mutation = Box<dyn Fn(&mut Decision)>;
        let mutations: Vec<Mutation> = vec![
            Box::new(|d| d.seq += 1),
            Box::new(|d| d.at = Micros(d.at.0 + 1)),
            Box::new(|d| d.knob = Knob::ReadaheadMax),
            Box::new(|d| d.from += 1),
            Box::new(|d| d.to += 1),
            Box::new(|d| d.reason = Reason::Gradient),
            Box::new(|d| d.stat = None),
            Box::new(|d| d.stat = Some(1.5000001)),
            Box::new(|d| d.log_ratio = None),
            Box::new(|d| d.log_ratio = Some(-0.1000001)),
            Box::new(|d| d.est.btlbw = None),
            Box::new(|d| d.est.rtprop = Some(0.051)),
            Box::new(|d| d.est.rtprop_age = None),
            Box::new(|d| d.est.r1 = Some(2.0)),
            Box::new(|d| d.est.r1_age = Some(Micros(1))),
            Box::new(|d| d.est.r1_confident = true),
            Box::new(|d| d.est.error_rate = 0.1),
            Box::new(|d| d.est.throttle_rate = 0.1),
            Box::new(|d| d.est.other_error_rate = 0.1),
            Box::new(|d| d.est.app_limited_fraction = 0.6),
            Box::new(|d| d.seed += 1),
        ];
        for (i, m) in mutations.iter().enumerate() {
            let mut d = dec(0);
            m(&mut d);
            assert_ne!(hash_of(d), base, "mutation {i} did not change the hash");
        }
        // The running count is part of the hash too.
        let mut two = DecisionLog::new();
        two.push(dec(0));
        two.push(dec(0));
        assert_ne!(two.fold_hash(), base);
    }

    #[test]
    fn reason_strings_are_unique_snake_case() {
        let mut seen = BTreeSet::new();
        for r in Reason::ALL {
            let s = r.as_str();
            assert!(!s.is_empty());
            assert!(
                s.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'),
                "{s} is not snake_case"
            );
            assert!(!s.starts_with('_') && !s.ends_with('_') && !s.contains("__"));
            assert!(seen.insert(s), "duplicate label {s}");
        }
        assert_eq!(seen.len(), Reason::ALL.len());
    }
}
