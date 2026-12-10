//! Scheduling policy of the [`PartUploader`](crate::upload::PartUploader):
//! when a part may be dispatched, and how its memory is reserved.
//!
//! The uploader itself is owned by one writer (`&mut self`); what makes its
//! scheduling a concurrency question is the memory budget it shares with
//! every other uploader and reader. The rules here are the ones that keep a
//! set of uploaders on one budget deadlock-free:
//!
//! * at most `concurrency` parts of one upload in flight
//!   ([`must_wait_for_slot`]);
//! * a part's bytes are reserved without waiting when possible; with none
//!   of its own parts in flight an upload over-commits (it holds nothing
//!   that others could be waiting for, and it must make progress); otherwise
//!   it waits for budget *or* for one of its own parts to finish, whichever
//!   comes first ([`reserve_step`]).
//!
//! Self-contained (see `sm/mod.rs`).

/// What [`reserve_step`] tells the uploader to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reserve {
    /// The non-waiting acquisition succeeded: use it.
    Got,
    /// Nothing of this upload is in flight: over-commit the budget.
    Force,
    /// Wait for the budget or for one of this upload's parts, then retry.
    Wait,
}

/// The next step of the reservation loop for one part, given whether the
/// non-waiting acquisition just succeeded and how many of this upload's
/// parts are in flight.
pub(crate) fn reserve_step(acquired_now: bool, in_flight: usize) -> Reserve {
    if acquired_now {
        Reserve::Got
    } else if in_flight == 0 {
        Reserve::Force
    } else {
        Reserve::Wait
    }
}

/// Whether one of this upload's parts must finish before another may be
/// dispatched.
pub(crate) fn must_wait_for_slot(in_flight: usize, concurrency: usize) -> bool {
    in_flight >= concurrency
}

/// Whether part `part_number` (1-based) would exceed the service's limit.
pub(crate) fn exceeds_max_parts(part_number: u32, max_parts: u32) -> bool {
    part_number > max_parts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserve_policy() {
        assert_eq!(reserve_step(true, 0), Reserve::Got);
        assert_eq!(reserve_step(true, 5), Reserve::Got);
        assert_eq!(reserve_step(false, 0), Reserve::Force);
        assert_eq!(reserve_step(false, 1), Reserve::Wait);
    }

    #[test]
    fn slots_and_limits() {
        assert!(!must_wait_for_slot(2, 3));
        assert!(must_wait_for_slot(3, 3));
        assert!(!exceeds_max_parts(10_000, 10_000));
        assert!(exceeds_max_parts(10_001, 10_000));
    }
}
