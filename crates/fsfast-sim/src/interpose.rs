//! The per-world context behind the libc interposer (docs/DST_PLAN.md
//! section 4.2, "Dependencies we do not control").
//!
//! The `dst` binary defines `clock_gettime`, `getrandom` and `getentropy`
//! (src/bin/dst/interpose.rs). Each consults the thread-local context kept
//! here: on a world thread, random bytes come from the world's
//! dependency-entropy stream, `CLOCK_REALTIME` from the world's wall clock
//! and the monotonic clocks from its virtual clock; on any other thread
//! (or with the context switched off) the call falls through to libc. The
//! context is per thread, so worlds may run one after another or side by
//! side in one process.
//!
//! Only the `dst` binary links the overrides. A library user (for example
//! `cargo test -p fsfast-sim`) gets the context but no interposition;
//! [`available`] says which case applies, and worlds exclude values that
//! only the interposer makes deterministic when it is absent.
//!
//! Everything here is `Copy` data in a const-initialised thread-local with
//! no destructor, so the overrides can read it at any point of a thread's
//! life, including thread start-up and teardown, without allocating.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::rng::mix64;

/// The virtual epoch every world's wall clock starts at:
/// 2026-01-01T00:00:00Z.
pub const WALL_EPOCH_SECS: u64 = 1_767_225_600;

/// The value every world's monotonic clock starts at (seconds), an
/// arbitrary positive constant like a machine's uptime.
pub const MONO_EPOCH_SECS: u64 = 10_000;

/// What the interposer does for one world thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ctx {
    /// Serve `clock_gettime` from the world clocks.
    pub clock: bool,
    /// Serve `getrandom`/`getentropy` from the world stream.
    pub random: bool,
    /// Virtual nanoseconds since the world started (updated by the world
    /// as its paused tokio clock advances).
    pub virt_nanos: u64,
    /// Extra nanoseconds added to `CLOCK_REALTIME` (wall-clock skew; may
    /// be negative).
    pub wall_skew_nanos: i64,
    rng_state: u64,
    random_calls: u64,
    clock_calls: u64,
}

thread_local! {
    static CTX: Cell<Option<Ctx>> = const { Cell::new(None) };
}

static AVAILABLE: AtomicBool = AtomicBool::new(false);

/// Declare that the overrides are linked into this executable (called once
/// by the `dst` binary at start-up).
pub fn set_available() {
    AVAILABLE.store(true, Ordering::Relaxed);
}

/// Whether the overrides are linked into this executable.
pub fn available() -> bool {
    AVAILABLE.load(Ordering::Relaxed)
}

/// Install a context on this thread, seeded from `seed`.
pub fn enter(seed: u64, clock: bool, random: bool) {
    CTX.with(|c| {
        c.set(Some(Ctx {
            clock,
            random,
            virt_nanos: 0,
            wall_skew_nanos: 0,
            rng_state: mix64(seed ^ 0xd1ce_5eed),
            random_calls: 0,
            clock_calls: 0,
        }))
    });
}

/// Remove this thread's context.
pub fn leave() {
    CTX.with(|c| c.set(None));
}

/// This thread's context.
pub fn current() -> Option<Ctx> {
    CTX.with(Cell::get)
}

fn update(f: impl FnOnce(&mut Ctx)) {
    CTX.with(|c| {
        if let Some(mut ctx) = c.get() {
            f(&mut ctx);
            c.set(Some(ctx));
        }
    });
}

/// Set the world's virtual elapsed time (nanoseconds since world start).
pub fn set_virtual_nanos(n: u64) {
    update(|c| c.virt_nanos = c.virt_nanos.max(n));
}

/// Set the wall-clock skew in nanoseconds.
pub fn set_wall_skew_nanos(n: i64) {
    update(|c| c.wall_skew_nanos = n);
}

/// `(random calls, clock calls)` that reached the interposer on this
/// thread, served or passed through (so the counts do not depend on the
/// on/off switches); folded into the trace hash.
///
/// Zero-length random requests are not counted: they draw nothing, and
/// libraries issue them as one-time, process-wide availability probes
/// (getrandom 0.4's Linux backend calls `getrandom(NULL, 0, 0)` once per
/// process), so counting them would make the hash depend on which world
/// of the process ran first (docs/dst/findings.md F-spike-001).
pub fn counters() -> (u64, u64) {
    current().map_or((0, 0), |c| (c.random_calls, c.clock_calls))
}

/// Which clock a `clock_gettime` call asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClockKind {
    /// `CLOCK_REALTIME` and its coarse variant.
    Realtime,
    /// `CLOCK_MONOTONIC`, `_RAW`, `_COARSE`, `CLOCK_BOOTTIME`.
    Monotonic,
}

/// The time an interposed clock read returns on this thread, as
/// `(seconds, nanoseconds)`, or `None` to fall through to libc.
pub fn clock_value(kind: ClockKind) -> Option<(u64, u32)> {
    let mut out = None;
    update(|c| {
        c.clock_calls += 1;
        if !c.clock {
            return;
        }
        let nanos = match kind {
            ClockKind::Realtime => {
                let base = i128::from(WALL_EPOCH_SECS) * 1_000_000_000
                    + i128::from(c.virt_nanos)
                    + i128::from(c.wall_skew_nanos);
                base.max(0) as u128
            }
            ClockKind::Monotonic => {
                u128::from(MONO_EPOCH_SECS) * 1_000_000_000 + u128::from(c.virt_nanos)
            }
        };
        out = Some((
            (nanos / 1_000_000_000) as u64,
            (nanos % 1_000_000_000) as u32,
        ));
    });
    out
}

/// Fill `buf` from this thread's world stream; `false` to fall through to
/// libc.
///
/// An empty `buf` is answered (served when the world serves randomness)
/// but not counted; see [`counters`].
pub fn fill_random(buf: &mut [u8]) -> bool {
    if buf.is_empty() {
        return current().is_some_and(|c| c.random);
    }
    let mut served = false;
    update(|c| {
        c.random_calls += 1;
        if !c.random {
            return;
        }
        for chunk in buf.chunks_mut(8) {
            c.rng_state = c.rng_state.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let v = mix64(c.rng_state).to_le_bytes();
            chunk.copy_from_slice(&v[..chunk.len()]);
        }
        served = true;
    });
    served
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_is_per_thread_and_seeded() {
        assert!(current().is_none());
        assert!(clock_value(ClockKind::Realtime).is_none());
        let mut a = [0u8; 16];
        assert!(!fill_random(&mut a));
        enter(5, true, true);
        assert!(fill_random(&mut a));
        assert_eq!(clock_value(ClockKind::Realtime), Some((WALL_EPOCH_SECS, 0)));
        set_virtual_nanos(1_500_000_000);
        assert_eq!(
            clock_value(ClockKind::Monotonic),
            Some((MONO_EPOCH_SECS + 1, 500_000_000))
        );
        assert_eq!(counters(), (1, 2));
        let other = std::thread::spawn(current).join().unwrap();
        assert!(other.is_none());
        leave();
        enter(5, true, true);
        let mut b = [0u8; 16];
        fill_random(&mut b);
        assert_eq!(a, b);
        leave();
    }

    /// F-spike-001: a zero-length request (getrandom's once-per-process
    /// availability probe) must not change the counters, served or not,
    /// nor advance the stream.
    #[test]
    fn zero_length_random_is_not_counted() {
        for random in [true, false] {
            enter(9, true, random);
            assert_eq!(fill_random(&mut []), random);
            assert_eq!(counters(), (0, 0));
            let mut a = [0u8; 8];
            assert_eq!(fill_random(&mut a), random);
            assert_eq!(counters(), (1, 0));
            leave();
            if random {
                enter(9, true, true);
                let mut b = [0u8; 8];
                fill_random(&mut b);
                assert_eq!(a, b, "the probe must not advance the stream");
                leave();
            }
        }
        assert!(!fill_random(&mut []), "no context: fall through");
    }
}
