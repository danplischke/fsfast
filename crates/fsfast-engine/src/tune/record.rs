//! The bridge from the engine's [`RequestRecord`] to the tuner's
//! [`Observation`].

use super::observe::{Micros, Observation, Signal};
use crate::stats::RequestRecord;

/// Build an observation from a transport [`RequestRecord`] plus what the
/// record does not carry.
pub fn observation(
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

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use proptest::prelude::*;

    use super::*;
    use crate::stats::OpKind;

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
            let o = observation(&r, Micros(5), Micros(9), Signal::None, None);
            prop_assert_eq!(o.app_limited(), r.app_limited());
            prop_assert_eq!(o.ttfb, ttfb.map(Micros));
        }
    }
}
