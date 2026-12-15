//! Observations: what the tuner learns from one completed wire request
//! (PLAN §4.9 "Observations" and "App-limited samples").
//!
//! Everything here is pure data. Times are [`Micros`] since the tuner was
//! created; the live shell converts from the engine clock (decision D-1).

use std::time::Duration;

use crate::stats::{OpKind, PriceClass, RequestRecord};

/// The smallest amount of useful work one successful request counts for
/// (decision D-6): metadata and small-file traffic have a defined cost per
/// unit instead of an infinite one.
pub const WORK_FLOOR: u64 = 4096;

/// A time or duration in microseconds since the tuner was created.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Micros(pub u64);

impl Micros {
    /// Zero.
    pub const ZERO: Micros = Micros(0);

    /// `self + rhs`, saturating at `u64::MAX`.
    pub fn saturating_add(self, rhs: Micros) -> Micros {
        Micros(self.0.saturating_add(rhs.0))
    }

    /// `self - rhs`, saturating at zero.
    pub fn saturating_sub(self, rhs: Micros) -> Micros {
        Micros(self.0.saturating_sub(rhs.0))
    }

    /// The value in seconds.
    pub fn as_secs_f64(self) -> f64 {
        self.0 as f64 / 1_000_000.0
    }

    /// A [`Duration`] as microseconds (saturating).
    pub fn from_duration(d: Duration) -> Micros {
        Micros(u64::try_from(d.as_micros()).unwrap_or(u64::MAX))
    }
}

/// The congestion-relevant outcome of a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Signal {
    /// No congestion signal.
    None,
    /// The server asked the client to slow down (429, 503 SlowDown, ...).
    Throttle,
    /// The request timed out.
    Timeout,
    /// The connection broke in the middle of a body.
    MidBody,
    /// Any other failure.
    Error,
}

impl Signal {
    /// Number of variants.
    pub const COUNT: usize = 5;
    /// All variants in declaration order.
    pub const ALL: [Signal; Signal::COUNT] = [
        Signal::None,
        Signal::Throttle,
        Signal::Timeout,
        Signal::MidBody,
        Signal::Error,
    ];

    /// Index into a `[_; Signal::COUNT]` array.
    pub fn index(self) -> usize {
        self as usize
    }
}

/// One completed wire request, as the tuner sees it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Observation {
    /// When the request was issued.
    pub issued_at: Micros,
    /// When it completed.
    pub at: Micros,
    /// Operation kind.
    pub op: OpKind,
    /// Price class.
    pub class: PriceClass,
    /// Whether it succeeded.
    pub ok: bool,
    /// Congestion signal, if any.
    pub signal: Signal,
    /// Server-provided `Retry-After`, when any.
    pub retry_after: Option<Micros>,
    /// Time to the response head.
    pub ttfb: Option<Micros>,
    /// Payload bytes received.
    pub bytes_in: u64,
    /// Payload bytes sent.
    pub bytes_out: u64,
    /// Requests in flight when it was issued, counting itself (0: unknown).
    pub in_flight_at_issue: u32,
    /// Concurrency limit when it was issued (0: unknown).
    pub limit_at_issue: u32,
    /// Whether a caller awaited it (false for readahead and prefetch).
    pub waiter: bool,
}

impl Observation {
    /// Whether the request was issued app-limited: the same rule as
    /// [`RequestRecord::app_limited`] (nobody awaited it, or the endpoint
    /// had spare permits).
    pub fn app_limited(&self) -> bool {
        !self.waiter || (self.limit_at_issue > 0 && self.in_flight_at_issue < self.limit_at_issue)
    }

    /// The payload that sizes the request: the larger direction.
    pub fn payload_bytes(&self) -> u64 {
        self.bytes_in.max(self.bytes_out)
    }

    /// Useful work done: `max(payload, WORK_FLOOR)` for a successful
    /// request, zero for a failed one (decision D-6).
    pub fn useful_units(&self) -> u64 {
        if self.ok {
            self.payload_bytes().max(WORK_FLOOR)
        } else {
            0
        }
    }

    /// Build an observation from a transport [`RequestRecord`] plus what
    /// the record does not carry.
    pub fn from_record(
        r: &RequestRecord,
        issued_at: Micros,
        at: Micros,
        signal: Signal,
        retry_after: Option<Micros>,
    ) -> Observation {
        Observation {
            issued_at,
            at,
            op: r.op,
            class: r.class,
            ok: r.ok,
            signal,
            retry_after,
            ttfb: r.ttfb.map(Micros::from_duration),
            bytes_in: r.bytes_in,
            bytes_out: r.bytes_out,
            in_flight_at_issue: r.in_flight_at_issue,
            limit_at_issue: r.limit_at_issue,
            waiter: r.waiter,
        }
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn obs(ok: bool, bytes_in: u64, bytes_out: u64) -> Observation {
        Observation {
            issued_at: Micros(0),
            at: Micros(10),
            op: OpKind::Read,
            class: PriceClass::Get,
            ok,
            signal: Signal::None,
            retry_after: None,
            ttfb: None,
            bytes_in,
            bytes_out,
            in_flight_at_issue: 1,
            limit_at_issue: 0,
            waiter: true,
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(crate::proptest_cases(256)))]

        #[test]
        fn app_limited_matches_request_record(
            waiter in any::<bool>(),
            in_flight in 0u32..64,
            limit in 0u32..64,
            ok in any::<bool>(),
            ttfb in proptest::option::of(0u64..10_000_000),
        ) {
            let mut r = RequestRecord::new(OpKind::Read, Duration::from_millis(1), ok);
            r.waiter = waiter;
            r.in_flight_at_issue = in_flight;
            r.limit_at_issue = limit;
            r.ttfb = ttfb.map(Duration::from_micros);
            let o = Observation::from_record(&r, Micros(5), Micros(9), Signal::None, None);
            prop_assert_eq!(o.app_limited(), r.app_limited());
            prop_assert_eq!(o.ttfb, ttfb.map(Micros));
        }
    }

    #[test]
    fn useful_units_floor_and_failed_requests() {
        assert_eq!(obs(true, 0, 0).useful_units(), WORK_FLOOR);
        assert_eq!(obs(true, 100, 0).useful_units(), WORK_FLOOR);
        assert_eq!(obs(true, WORK_FLOOR, 0).useful_units(), WORK_FLOOR);
        assert_eq!(obs(true, 1 << 20, 0).useful_units(), 1 << 20);
        assert_eq!(obs(true, 0, 8 << 20).useful_units(), 8 << 20);
        assert_eq!(obs(false, 1 << 20, 0).useful_units(), 0);
        assert_eq!(obs(false, 0, 0).useful_units(), 0);
    }

    #[test]
    fn micros_saturate() {
        assert_eq!(Micros(u64::MAX).saturating_add(Micros(1)), Micros(u64::MAX));
        assert_eq!(Micros(1).saturating_sub(Micros(5)), Micros::ZERO);
        assert_eq!(Micros(2_500_000).as_secs_f64(), 2.5);
        assert_eq!(
            Micros::from_duration(Duration::from_millis(3)),
            Micros(3000)
        );
    }
}
