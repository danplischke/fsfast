//! Canary worlds (docs/DST_PLAN.md section 4.7): each folds one
//! deliberately nondeterministic value into the trace. The self-check must
//! detect every one of them with the detector listed for it in
//! [`crate::check::CANARIES`]; that is the evidence that the detectors
//! work. `canary-control` is the negative control: it must never be
//! flagged.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crate::trace::Tag;
use crate::world::{Sim, WorldSpec};

/// A deterministic world using every seam (the negative control).
pub const CONTROL: WorldSpec = WorldSpec {
    name: "canary-control",
    about: "negative control: spawns, sleeps, entropy and blocking through the seams",
    body: |sim| Box::pin(control(sim)),
};

async fn control(sim: Sim) {
    let mut tasks = Vec::new();
    for i in 0..3u64 {
        let s = sim.clone();
        tasks.push(fsfast_core::task::spawn(async move {
            tokio::time::sleep(Duration::from_millis(10 * (3 - i))).await;
            let v = fsfast_core::entropy::u64_in(0..1000);
            let b = fsfast_core::blocking::spawn_blocking(move || Ok(v * 2)).await;
            s.trace()
                .record(Tag::Note, &[i, v], || format!("task {i} drew {v} -> {b:?}"));
        }));
    }
    for t in tasks {
        let _ = t.await;
    }
    let now = fsfast_core::clock::wall_now();
    sim.trace()
        .record_fmt(Tag::Note, format_args!("seam wall clock {now:?}"));
}

/// Iteration order of a `HashMap` with std's default hasher.
pub const HASHMAP: WorldSpec = WorldSpec {
    name: "canary-hashmap",
    about: "iterates a HashMap with the default (randomly keyed) hasher",
    body: |sim| {
        Box::pin(async move {
            let m: HashMap<u32, u32> = (0..64).map(|i| (i, i)).collect();
            let order: Vec<u32> = m.keys().copied().collect();
            sim.trace()
                .record_fmt(Tag::Note, format_args!("hashmap order {order:?}"));
        })
    },
};

/// A real `spawn_blocking` racing the world's tasks (bypassing the seam).
pub const SPAWN_BLOCKING: WorldSpec = WorldSpec {
    name: "canary-spawn-blocking",
    about: "a real tokio spawn_blocking with a real sleep, raced against yields",
    body: |sim| {
        Box::pin(async move {
            // dst-allow(spawn-blocking): the canary is the violation.
            #[allow(clippy::disallowed_methods)]
            let mut h = tokio::task::spawn_blocking(|| {
                std::thread::sleep(Duration::from_micros(300));
            });
            let mut yields = 0u64;
            loop {
                tokio::select! {
                    biased;
                    _ = &mut h => break,
                    _ = tokio::task::yield_now() => yields += 1,
                }
            }
            sim.trace()
                .record(Tag::Note, &[yields], || format!("{yields} yields"));
        })
    },
};

/// The process id in a name.
pub const PID: WorldSpec = WorldSpec {
    name: "canary-pid",
    about: "std::process::id() in a file name",
    body: |sim| {
        Box::pin(async move {
            let name = format!(".tmp.fsfast-{}", std::process::id());
            sim.trace().record_str(Tag::Note, &name);
        })
    },
};

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// A process-global counter in an id.
pub const STATIC_COUNTER: WorldSpec = WorldSpec {
    name: "canary-static-counter",
    about: "a static counter in an id",
    body: |sim| {
        Box::pin(async move {
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            sim.trace()
                .record_fmt(Tag::Note, format_args!("conn-id-{id}"));
        })
    },
};

/// Randomness from the raw `getrandom` system call, as aws-lc obtains it
/// (`aws-lc-sys/aws-lc/crypto/rand_extra/urandom.c`): no libc function is
/// involved, so the interposer cannot reach it. Expected to stay red by
/// design; it documents the TLS limit.
pub const RAW_GETRANDOM: WorldSpec = WorldSpec {
    name: "canary-raw-getrandom",
    about: "random bytes from the raw getrandom syscall (what aws-lc does)",
    body: |sim| {
        Box::pin(async move {
            let bytes = raw_getrandom();
            sim.trace()
                .record_fmt(Tag::Note, format_args!("raw random {bytes:?}"));
        })
    },
};

#[cfg(target_os = "linux")]
fn raw_getrandom() -> [u8; 16] {
    let mut buf = [0u8; 16];
    // SAFETY: `buf` is valid for 16 bytes of writes for the duration of
    // the call; SYS_getrandom writes at most `len` bytes.
    let _ = unsafe { libc::syscall(libc::SYS_getrandom, buf.as_mut_ptr(), buf.len(), 0) };
    buf
}

#[cfg(not(target_os = "linux"))]
fn raw_getrandom() -> [u8; 16] {
    // No interposer outside Linux, so any operating-system randomness is as
    // unseedable as the raw system call: the keys of a fresh `RandomState`.
    // (The address of a fresh allocation, used before, is the same in both
    // runs of a double run in one process: the allocator hands the freed
    // block out again.)
    use std::hash::BuildHasher;
    #[allow(clippy::disallowed_types)] // the canary is the violation
    let k = std::collections::hash_map::RandomState::new().hash_one(0u64);
    let mut out = [0u8; 16];
    out[..8].copy_from_slice(&k.to_le_bytes());
    out
}

/// `SystemTime::now()` read directly (bypassing the clock seam).
pub const WALL_CLOCK: WorldSpec = WorldSpec {
    name: "canary-wall-clock",
    about: "SystemTime::now() read directly",
    body: |sim| {
        Box::pin(async move {
            tokio::time::sleep(Duration::from_secs(5)).await;
            #[allow(clippy::disallowed_methods)] // the canary is the violation
            let t = std::time::SystemTime::now();
            sim.trace()
                .record_fmt(Tag::Note, format_args!("wall {t:?}"));
        })
    },
};

/// `std::time::Instant::now()` read directly (bypassing tokio's clock).
pub const INSTANT: WorldSpec = WorldSpec {
    name: "canary-instant",
    about: "std::time::Instant::now() read directly",
    body: |sim| {
        Box::pin(async move {
            #[allow(clippy::disallowed_methods)] // the canary is the violation
            let a = std::time::Instant::now();
            tokio::time::sleep(Duration::from_secs(1)).await;
            sim.tick();
            #[allow(clippy::disallowed_methods)]
            let d = a.elapsed();
            sim.trace()
                .record_fmt(Tag::Note, format_args!("std elapsed {d:?}"));
        })
    },
};

/// All canary worlds.
pub const ALL: [WorldSpec; 8] = [
    CONTROL,
    HASHMAP,
    SPAWN_BLOCKING,
    PID,
    STATIC_COUNTER,
    RAW_GETRANDOM,
    WALL_CLOCK,
    INSTANT,
];
