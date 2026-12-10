//! The retry decision of [`retry_notify`](crate::retry::retry_notify): after
//! a failed attempt, give up or wait how long.
//!
//! `retry.rs` runs the attempts, the deadline timer and the sleep; this file
//! decides. The random draw (the full-jitter delay, through the entropy
//! seam) and the clock are passed as closures and called exactly when the
//! loop called them before the extraction, so a simulation run draws the
//! same numbers in the same order.
//!
//! Per call, nothing shared between threads. Self-contained (see
//! `sm/mod.rs`).

use std::time::Duration;

/// What to do after a failed attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    /// Return the attempt's error.
    GiveUp,
    /// Wait this long, then try again.
    Retry(Duration),
}

/// Upper bound of the jittered delay before retry `retry` (0-based):
/// `min(max_delay, base_delay * 2^retry)`.
pub(crate) fn backoff_cap(base_delay: Duration, max_delay: Duration, retry: u32) -> Duration {
    let factor = 1u32.checked_shl(retry.min(31)).unwrap_or(u32::MAX);
    base_delay
        .checked_mul(factor)
        .unwrap_or(max_delay)
        .min(max_delay)
}

/// Decide after attempt `attempt` (1-based) failed.
///
/// * `max_attempts`: total attempts allowed (0 counts as 1);
/// * `retryable`: whether the error may be retried;
/// * `draw(retry)`: the jittered delay for retry `retry` (0-based), called
///   only when a retry is still possible;
/// * `hint()`: a server's `Retry-After`, capped at `max_delay`, raising the
///   delay;
/// * `crosses_deadline(delay)`: whether waiting `delay` would reach the
///   call's deadline (then the error is returned without sleeping).
pub(crate) fn after_failure(
    attempt: u32,
    max_attempts: u32,
    retryable: bool,
    draw: impl FnOnce(u32) -> Duration,
    hint: impl FnOnce() -> Option<Duration>,
    max_delay: Duration,
    crosses_deadline: impl FnOnce(Duration) -> bool,
) -> Step {
    if attempt >= max_attempts.max(1) || !retryable {
        return Step::GiveUp;
    }
    let mut delay = draw(attempt - 1);
    if let Some(h) = hint() {
        delay = delay.max(h.min(max_delay));
    }
    if crosses_deadline(delay) {
        return Step::GiveUp;
    }
    Step::Retry(delay)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn caps_double_and_saturate() {
        assert_eq!(backoff_cap(MS, 10 * MS, 0), MS);
        assert_eq!(backoff_cap(MS, 10 * MS, 3), 8 * MS);
        assert_eq!(backoff_cap(MS, 10 * MS, 4), 10 * MS);
        assert_eq!(backoff_cap(Duration::MAX, 10 * MS, 40), 10 * MS);
    }

    #[test]
    fn decisions() {
        let never = |_| false;
        assert_eq!(
            after_failure(1, 3, true, |_| MS, || None, MS, never),
            Step::Retry(MS)
        );
        assert_eq!(
            after_failure(3, 3, true, |_| panic!("no draw"), || None, MS, never),
            Step::GiveUp
        );
        assert_eq!(
            after_failure(1, 3, false, |_| panic!("no draw"), || None, MS, never),
            Step::GiveUp
        );
        assert_eq!(
            after_failure(1, 0, true, |_| panic!("no draw"), || None, MS, never),
            Step::GiveUp,
            "0 attempts count as 1"
        );
        assert_eq!(
            after_failure(1, 3, true, |_| MS, || Some(10 * MS), 5 * MS, never),
            Step::Retry(5 * MS),
            "hint raises the delay up to max_delay"
        );
        assert_eq!(
            after_failure(1, 3, true, |_| MS, || None, MS, |_| true),
            Step::GiveUp
        );
    }
}
