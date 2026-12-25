//! Speed of `sync` against `parking_lot` and of `log` against `tracing`.
//! Not a gate (timings are noise on a shared machine): run it by hand and
//! quote the output with machine, load and number of runs.
//!
//! ```sh
//! cargo test -p fsfast-core --release --test log_sync_throughput -- --ignored --nocapture
//! ```

use std::hint::black_box;
use std::sync::Barrier;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use fsfast_core::log::{self, Event, Filter, Level, Metadata, Sink, StderrSink};
use fsfast_core::sync::{ForkMutex, Mutex, RwLock};

const RUNS: usize = 15;

/// Prints median, least and greatest of alternating runs of both sides.
fn compare(name: &str, unit: &str, mut ours: impl FnMut() -> f64, mut old: impl FnMut() -> f64) {
    let (mut a, mut b) = (Vec::new(), Vec::new());
    for _ in 0..RUNS {
        a.push(ours());
        b.push(old());
    }
    a.sort_by(f64::total_cmp);
    b.sort_by(f64::total_cmp);
    let show = |v: &[f64]| format!("{:>8.2} [{:.2}..{:.2}]", v[RUNS / 2], v[0], v[RUNS - 1]);
    println!(
        "{name:<40} ours {:<30} old {:<30} {unit}",
        show(&a),
        show(&b)
    );
}

/// Nanoseconds per call.
fn per_call(calls: u32, mut f: impl FnMut()) -> f64 {
    let start = Instant::now();
    for _ in 0..calls {
        f();
    }
    start.elapsed().as_secs_f64() * 1e9 / f64::from(calls)
}

/// Runs `op` on `threads` threads for 40 ms. Returns million calls per
/// second in all, and the least thread's part of a fair share.
fn contended(threads: usize, op: impl Fn(usize) + Sync) -> (f64, f64) {
    let (stop, start) = (AtomicBool::new(false), Barrier::new(threads + 1));
    let (counts, elapsed) = std::thread::scope(|s| {
        let workers: Vec<_> = (0..threads)
            .map(|i| {
                let (stop, start, op) = (&stop, &start, &op);
                s.spawn(move || {
                    start.wait();
                    let mut n = 0u64;
                    while !stop.load(Ordering::Relaxed) {
                        op(i);
                        n += 1;
                    }
                    n
                })
            })
            .collect();
        start.wait();
        let begin = Instant::now();
        std::thread::sleep(Duration::from_millis(40));
        stop.store(true, Ordering::Relaxed);
        let counts: Vec<u64> = workers.into_iter().map(|w| w.join().unwrap()).collect();
        (counts, begin.elapsed())
    });
    let all: u64 = counts.iter().sum();
    let least = *counts.iter().min().unwrap() as f64 * threads as f64 / all as f64;
    (all as f64 / elapsed.as_secs_f64() / 1e6, least)
}

/// About `n` steps of work that is not optimised away.
fn work(n: u32) {
    for i in 0..n {
        black_box(i);
    }
}

// spec: none
// A measurement, not a requirement (CLAUDE.md, "Benchmarks").
#[test]
#[ignore = "a benchmark: run by hand in a release build"]
fn locks_against_parking_lot() {
    const N: u32 = 2_000_000;
    let (ours, old) = (Mutex::new(0u64), parking_lot::Mutex::new(0u64));
    let (ours_rw, old_rw) = (RwLock::new(0u64), parking_lot::RwLock::new(0u64));
    let fork = ForkMutex::new(0u64);
    compare(
        "Mutex, free",
        "ns",
        || per_call(N, || *black_box(&ours).lock() += 1),
        || per_call(N, || *black_box(&old).lock() += 1),
    );
    compare(
        "ForkMutex, free, vs Mutex",
        "ns",
        || per_call(N, || *black_box(&fork).lock() += 1),
        || per_call(N, || *black_box(&old).lock() += 1),
    );
    compare(
        "RwLock read, free",
        "ns",
        || {
            per_call(N, || {
                black_box(*black_box(&ours_rw).read());
            })
        },
        || {
            per_call(N, || {
                black_box(*black_box(&old_rw).read());
            })
        },
    );
    compare(
        "RwLock write, free",
        "ns",
        || per_call(N, || *black_box(&ours_rw).write() += 1),
        || per_call(N, || *black_box(&old_rw).write() += 1),
    );
    for threads in [2, 4] {
        for (what, inside, outside) in [("tight", 0, 0), ("50 in, 200 out", 50, 200)] {
            for (share, unit) in [(false, "M/s"), (true, "least/fair share")] {
                let pick = |(rate, least): (f64, f64)| if share { least } else { rate };
                compare(
                    &format!("Mutex, {threads} threads, {what}"),
                    unit,
                    || {
                        pick(contended(threads, |_| {
                            let mut g = ours.lock();
                            *g += 1;
                            work(inside);
                            drop(g);
                            work(outside);
                        }))
                    },
                    || {
                        pick(contended(threads, |_| {
                            let mut g = old.lock();
                            *g += 1;
                            work(inside);
                            drop(g);
                            work(outside);
                        }))
                    },
                );
            }
        }
        // One writer among readers, as in the memory backend.
        for (share, unit) in [(false, "M/s"), (true, "least/fair share")] {
            let pick = |(rate, least): (f64, f64)| if share { least } else { rate };
            compare(
                &format!("RwLock, {threads} threads, one writes"),
                unit,
                || {
                    pick(contended(threads, |i| {
                        if i == 0 {
                            *ours_rw.write() += 1;
                        } else {
                            black_box(*ours_rw.read());
                        }
                        work(200);
                    }))
                },
                || {
                    pick(contended(threads, |i| {
                        if i == 0 {
                            *old_rw.write() += 1;
                        } else {
                            black_box(*old_rw.read());
                        }
                        work(200);
                    }))
                },
            );
        }
    }
}

/// Renders every line and throws it away, as the other side does.
struct Discard(StderrSink);

impl Sink for Discard {
    fn max_level(&self) -> Option<Level> {
        self.0.max_level()
    }
    fn enabled(&self, metadata: &Metadata) -> bool {
        self.0.enabled(metadata)
    }
    fn event(&self, event: &Event<'_>) {
        let at = fsfast_core::clock::wall_now();
        black_box(self.0.render(event, at)).ok();
    }
}

// spec: none
// A measurement, not a requirement (CLAUDE.md, "Benchmarks"). Both sides use
// the process's sink, as `fsf` does.
#[test]
#[ignore = "a benchmark: run by hand in a release build"]
fn events_against_tracing() {
    const FILTER: &str = "info,quiet=error";
    let path = "bucket/some/key";
    macro_rules! event {
        ($log:ident, $level:ident) => {
            $log::$level!(path, n = 5, error = %"no", "retrying the request")
        };
        ($log:ident, $level:ident, $target:literal) => {
            $log::$level!(target: $target, path, n = 5, error = %"no", "retrying the request")
        };
    }
    let disabled = |prefix: &str| {
        compare(
            &format!("{prefix}debug event, not wanted"),
            "ns",
            || per_call(5_000_000, || event!(log, debug)),
            || per_call(5_000_000, || event!(tracing, debug)),
        );
    };
    disabled("no sink: ");
    let filter = Filter::parse(FILTER).unwrap();
    log::set_global_default(Discard(StderrSink::new(filter, true))).unwrap();
    tracing_subscriber::fmt()
        .with_env_filter(FILTER)
        .with_writer(std::io::sink)
        .with_ansi(true)
        .init();
    disabled("");
    compare(
        "warning, target filtered out",
        "ns",
        || per_call(2_000_000, || event!(log, warn, "quiet")),
        || per_call(2_000_000, || event!(tracing, warn, "quiet")),
    );
    compare(
        "warning, rendered and discarded",
        "ns",
        || per_call(100_000, || event!(log, warn)),
        || per_call(100_000, || event!(tracing, warn)),
    );
}
