//! `buffered`, `buffer_unordered` and `join_all` against the `futures` crate.
//! Not a gate (timings are noise on a shared machine): run it by hand and
//! quote the output with machine, load and number of runs.
//!
//! ```sh
//! cargo test -p fsfast-core --release --test stream_bench -- --ignored --nocapture
//! ```

use std::collections::VecDeque;
use std::hint::black_box;
use std::pin::Pin;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Waker};
use std::time::Instant;

use fsfast_core::stream as ours;
use futures::stream as theirs;

const RUNS: usize = 31;

/// The other side of the futures: wakes them in the order they came in, one
/// each time the stream has nothing to do, as responses that arrive one by
/// one do; or all at once.
#[derive(Default)]
struct Remote(Mutex<VecDeque<Waker>>);

/// A future of `N` bytes that waits `waits` times.
struct Work<'a, const N: usize> {
    remote: &'a Remote,
    waits: u32,
    body: [u8; N],
}

impl<const N: usize> Future for Work<'_, N> {
    type Output = u8;
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<u8> {
        if self.waits == 0 {
            return Poll::Ready(black_box(self.body[N / 2]));
        }
        self.waits -= 1;
        self.remote.0.lock().unwrap().push_back(cx.waker().clone());
        Poll::Pending
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Arrival {
    OneByOne,
    AllAtOnce,
}

/// Poll to the end.
fn drive<T>(
    remote: &Remote,
    how: Arrival,
    mut poll: impl FnMut(&mut Context<'_>) -> Poll<Option<T>>,
) {
    // A waker of realistic cost: an `Arc`, as a runtime's is.
    #[derive(Default)]
    struct Task(AtomicBool);
    impl std::task::Wake for Task {
        fn wake(self: std::sync::Arc<Self>) {
            self.0.store(true, Ordering::Release);
        }
    }
    let waker = Waker::from(std::sync::Arc::new(Task::default()));
    let mut cx = Context::from_waker(&waker);
    loop {
        match poll(&mut cx) {
            Poll::Ready(None) => return,
            Poll::Ready(Some(v)) => drop(black_box(v)),
            Poll::Pending => {
                let mut woken = remote.0.lock().unwrap();
                match how {
                    Arrival::OneByOne => {
                        let one = woken.pop_front();
                        drop(woken);
                        if let Some(w) = one {
                            w.wake();
                        }
                    }
                    Arrival::AllAtOnce => {
                        let all = std::mem::take(&mut *woken);
                        drop(woken);
                        all.into_iter().for_each(Waker::wake);
                    }
                }
            }
        }
    }
}

/// Alternating runs; medians and the middle half per future.
fn compare(name: &str, futures: usize, mut ours: impl FnMut(), mut theirs: impl FnMut()) {
    let rounds = (20_000 / futures).max(1);
    let time = |f: &mut dyn FnMut()| {
        let t = Instant::now();
        (0..rounds).for_each(|_| f());
        t.elapsed().as_secs_f64() * 1e9 / (rounds * futures) as f64
    };
    let (mut a, mut b) = (Vec::new(), Vec::new());
    for run in 0..RUNS {
        if run % 2 == 0 {
            a.push(time(&mut ours));
            b.push(time(&mut theirs));
        } else {
            b.push(time(&mut theirs));
            a.push(time(&mut ours));
        }
    }
    a.sort_by(f64::total_cmp);
    b.sort_by(f64::total_cmp);
    let q = |v: &[f64], i| v[RUNS * i / 4];
    println!(
        "{name:<56} ours {:>7.1} ({:.1}-{:.1})  futures {:>7.1} ({:.1}-{:.1})  ours/futures {:.2}",
        q(&a, 2),
        q(&a, 1),
        q(&a, 3),
        q(&b, 2),
        q(&b, 1),
        q(&b, 3),
        q(&a, 2) / q(&b, 2)
    );
}

fn streams<const N: usize>(limit: usize, waits: u32, how: Arrival) {
    let items = (limit * 4).max(256);
    let remote = Remote::default();
    let work = || {
        (0..items).map(|_| Work {
            remote: &remote,
            waits,
            body: [1u8; N],
        })
    };
    let label = match (waits, how) {
        (0, _) => "ready".to_owned(),
        (_, Arrival::OneByOne) => format!("{waits} waits, one by one"),
        (_, Arrival::AllAtOnce) => format!("{waits} waits, all at once"),
    };
    macro_rules! run {
        ($lib:ident, $method:ident) => {
            || {
                let s = $lib::StreamExt::$method($lib::iter(work()), limit);
                let mut s = std::pin::pin!(s);
                drive(&remote, how, |cx| $lib::Stream::poll_next(s.as_mut(), cx));
            }
        };
    }
    let name = format!("buffered({limit}), {N} B, {label}");
    compare(&name, items, run!(ours, buffered), run!(theirs, buffered));
    let name = format!("buffer_unordered({limit}), {N} B, {label}");
    compare(
        &name,
        items,
        run!(ours, buffer_unordered),
        run!(theirs, buffer_unordered),
    );
}

fn joins<const N: usize>(n: usize) {
    let remote = Remote::default();
    let work = || {
        (0..n).map(|_| Work {
            remote: &remote,
            waits: 1,
            body: [1u8; N],
        })
    };
    compare(
        &format!("join_all of {n}, {N} B, all at once"),
        n,
        || {
            let mut all = ours::join_all(work());
            drive(&remote, Arrival::AllAtOnce, |cx| {
                Pin::new(&mut all)
                    .poll(cx)
                    .map(|v| (v.len() != n).then_some(()))
            });
        },
        || {
            let mut all = futures::future::join_all(work());
            drive(&remote, Arrival::AllAtOnce, |cx| {
                Pin::new(&mut all)
                    .poll(cx)
                    .map(|v| (v.len() != n).then_some(()))
            });
        },
    );
}

// spec: none
// A measurement, not a requirement (CLAUDE.md, "Benchmarks").
#[test]
#[ignore = "a benchmark: run by hand in a release build"]
fn against_the_futures_crate() {
    println!("ns per future: median (middle half) of {RUNS} alternating runs");
    for limit in [16, 64, 1_000] {
        for (waits, how) in [
            (0, Arrival::OneByOne),
            (1, Arrival::OneByOne),
            (3, Arrival::OneByOne),
            (3, Arrival::AllAtOnce),
        ] {
            streams::<16>(limit, waits, how);
            streams::<4096>(limit, waits, how);
        }
    }
    streams::<400>(16, 1, Arrival::OneByOne);
    joins::<16>(16);
    joins::<16>(1_000);
    joins::<4096>(1_000);
}
