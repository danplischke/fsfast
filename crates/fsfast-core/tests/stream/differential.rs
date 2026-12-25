//! The same script on our types and on those of the `futures` crate.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::Pin;
use std::task::{Context, Poll, Waker};

use proptest::prelude::*;

use crate::harness::{Event, Input, Script, Scripted, Step, Task, World};

/// What the test does to a stream.
#[derive(Clone, Debug)]
enum Op {
    /// Add a future (sets only).
    Push(Script),
    Poll,
    /// Poll as another task from now on.
    Move,
    Wake(usize),
    WakeInput,
    Forget(usize),
}

/// A stream of either library.
trait Subject {
    fn add(&mut self, _: Scripted) {}
    fn poll(&mut self, cx: &mut Context<'_>) -> Poll<Option<usize>>;
    fn hint(&self) -> (usize, Option<usize>);
    fn len(&self) -> Option<usize> {
        None
    }
}

macro_rules! set {
    ($set:ty, $lib:ident, $push:ident) => {
        impl Subject for $set {
            fn add(&mut self, f: Scripted) {
                self.$push(f);
            }
            fn poll(&mut self, cx: &mut Context<'_>) -> Poll<Option<usize>> {
                $lib::Stream::poll_next(Pin::new(self), cx)
            }
            fn hint(&self) -> (usize, Option<usize>) {
                $lib::Stream::size_hint(self)
            }
            fn len(&self) -> Option<usize> {
                assert_eq!(self.is_empty(), self.len() == 0);
                Some(self.len())
            }
        }
    };
}

macro_rules! adapter {
    ($adapter:ty, $lib:ident) => {
        impl Subject for Pin<Box<$adapter>> {
            fn poll(&mut self, cx: &mut Context<'_>) -> Poll<Option<usize>> {
                $lib::Stream::poll_next(self.as_mut(), cx)
            }
            fn hint(&self) -> (usize, Option<usize>) {
                $lib::Stream::size_hint(self)
            }
        }
    };
}

use fsfast_core::stream as ours;
use futures::stream as theirs;

set!(ours::FuturesUnordered<Scripted>, ours, push);
set!(theirs::FuturesUnordered<Scripted>, theirs, push);
set!(ours::FuturesOrdered<Scripted>, ours, push_back);
set!(theirs::FuturesOrdered<Scripted>, theirs, push_back);
adapter!(ours::Buffered<Input>, ours);
adapter!(theirs::Buffered<Input>, theirs);
adapter!(ours::BufferUnordered<Input>, ours);
adapter!(theirs::BufferUnordered<Input>, theirs);

/// Run `ops`, then poll to the end if `finish`, then drop what is left.
///
/// `strict`: also check the wake-ups of the task against the contract of
/// `Poll::Pending` (std, core/src/task/poll.rs: "the function *must* also
/// ensure that the current task is scheduled to be awoken when progress can
/// be made") and of `Future::poll` ("only the `Waker` from the `Context`
/// passed to the most recent call should be scheduled to receive a wakeup").
fn run<S: Subject>(
    mut subject: S,
    world: World,
    ops: &[Op],
    finish: bool,
    strict: bool,
) -> Vec<Event> {
    let (mut task, mut waker) = Task::new();
    let poll = |subject: &mut S, task: &Task, waker: &Waker| {
        task.reset();
        let mut cx = Context::from_waker(waker);
        let result = catch_unwind(AssertUnwindSafe(|| subject.poll(&mut cx)));
        let waiting = matches!(result, Ok(Poll::Pending));
        world.log(match result {
            Ok(Poll::Pending) => Event::Pending,
            Ok(Poll::Ready(Some(id))) => Event::Item(id),
            Ok(Poll::Ready(None)) => Event::End,
            Err(_) => Event::Panicked,
        });
        waiting
    };
    let mut is_waiting = false;
    // The task that polled before the last `Move`.
    let mut old: Option<std::sync::Arc<Task>> = None;
    for op in ops {
        match op {
            Op::Push(script) => {
                subject.add(world.future(script.clone()));
                // The new future is work, but adding it wakes nobody: the
                // caller has to poll.
                is_waiting = false;
                old = None;
            }
            Op::Poll => {
                is_waiting = poll(&mut subject, &task, &waker);
                old = old.filter(|_| is_waiting);
            }
            Op::Move => {
                let left = task;
                (task, waker) = Task::new();
                is_waiting = poll(&mut subject, &task, &waker);
                left.reset();
                old = is_waiting.then_some(left);
            }
            Op::Wake(id) => world.wake(*id),
            Op::WakeInput => {
                // The scripted input keeps the wakers of all its polls.
                old = None;
                world.wake_input();
            }
            Op::Forget(id) => world.forget(*id),
        }
        if strict && is_waiting && world.work_left() {
            assert!(task.wakes() > 0, "work is left and the task was not woken");
        }
        if strict && let Some(old) = &old {
            assert_eq!(old.wakes(), 0, "a task that polled earlier was woken");
        }
        let (low, high) = subject.hint();
        world.log(Event::Hint(low, high));
        if let Some(len) = subject.len() {
            assert_eq!((len, Some(len)), (low, high));
        }
    }
    if finish {
        // Enough for every script; a future whose wakers were forgotten
        // stays, and is dropped with the set.
        for _ in 0..200 {
            poll(&mut subject, &task, &waker);
            if world.last() == Some(Event::End) {
                break;
            }
            if strict && world.last() == Some(Event::Pending) && world.work_left() {
                assert!(task.wakes() > 0, "work is left and the task was not woken");
            }
            // Whoever still waits is woken from outside, whether or not the
            // task was: the two libraries may differ in needless wake-ups.
            (0..64).for_each(|id| world.wake(id));
            world.wake_input();
        }
    }
    drop(subject);
    assert_eq!(world.alive(), 0, "a future outlived its set");
    // Late wake-ups go nowhere, and do no harm.
    (0..64).for_each(|id| world.wake(id));
    world.wake_input();
    world.trace()
}

fn step(panics: bool) -> impl Strategy<Value = Step> {
    (
        // A future that waits always keeps its waker or wakes itself, unless
        // it breaks the contract; then the run just drops it.
        prop::bool::weighted(0.9),
        prop_oneof![6 => Just(0usize), 2 => Just(1), 1 => Just(3)],
        prop::option::weighted(0.3, 0..12usize),
        prop::bool::weighted(if panics { 0.05 } else { 0.0 }),
    )
        .prop_map(|(keep, wake_self, wake_other, panic)| Step {
            keep,
            wake_self,
            wake_other,
            panic,
        })
}

fn script(panics: bool) -> impl Strategy<Value = Script> {
    (
        prop::collection::vec(step(panics), 0..5),
        prop::bool::weighted(0.3),
        prop::bool::weighted(0.2),
    )
        .prop_map(|(mut steps, wake_when_ready, wake_in_drop)| {
            // So that every run ends.
            for s in &mut steps {
                s.keep |= s.wake_self == 0;
            }
            Script {
                steps,
                wake_when_ready,
                wake_in_drop,
            }
        })
}

fn op(panics: bool) -> impl Strategy<Value = Op> {
    prop_oneof![
        3 => script(panics).prop_map(Op::Push),
        5 => Just(Op::Poll),
        1 => Just(Op::Move),
        4 => (0..16usize).prop_map(Op::Wake),
        1 => Just(Op::WakeInput),
        1 => (0..16usize).prop_map(Op::Forget),
    ]
}

/// Run the same on both and compare the traces.
macro_rules! same {
    ($ops:expr, $finish:expr, |$world:ident| $ours:expr, $theirs:expr) => {{
        let (ops, finish) = ($ops, $finish);
        let a = {
            let $world = World::default();
            run($ours, $world.clone(), &ops, finish, true)
        };
        let b = {
            let $world = World::default();
            run($theirs, $world.clone(), &ops, finish, false)
        };
        prop_assert_eq!(a, b);
    }};
}

fn items(panics: bool) -> impl Strategy<Value = Vec<(usize, Script)>> {
    prop::collection::vec(
        (
            prop_oneof![4 => Just(0usize), 1 => 1..3usize],
            script(panics),
        ),
        0..14,
    )
}

fn ops(panics: bool) -> impl Strategy<Value = Vec<Op>> {
    prop::collection::vec(op(panics), 0..60)
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 1500, failure_persistence: None, ..ProptestConfig::default() })]

    // spec: none
    // The expectation is the futures crate 0.3.34, futures-util
    // src/stream/futures_unordered/mod.rs: order of polls, outputs, drops,
    // panics and size hints.
    #[test]
    fn unordered_sets_agree(ops in ops(true), finish: bool) {
        same!(ops, finish, |_w| ours::FuturesUnordered::new(), theirs::FuturesUnordered::new());
    }

    // spec: none
    // futures-util 0.3.34, src/stream/futures_ordered.rs. No panics: there
    // the two differ on purpose (sets.rs, `a_panic_does_not_lose_...`).
    #[test]
    fn ordered_sets_agree(ops in ops(false), finish: bool) {
        same!(ops, finish, |_w| ours::FuturesOrdered::new(), theirs::FuturesOrdered::new());
    }

    // spec: none
    // futures-util 0.3.34, src/stream/stream/buffered.rs.
    #[test]
    fn buffered_agrees(items in items(false), ops in ops(false), limit in 1..8usize, finish: bool) {
        same!(ops, finish, |w|
            Box::pin(ours::StreamExt::buffered(w.input(items.clone()), limit)),
            Box::pin(theirs::StreamExt::buffered(w.input(items.clone()), limit)));
    }

    // spec: none
    // futures-util 0.3.34, src/stream/stream/buffer_unordered.rs.
    #[test]
    fn buffer_unordered_agrees(items in items(true), ops in ops(true), limit in 1..8usize, finish: bool) {
        same!(ops, finish, |w|
            Box::pin(ours::StreamExt::buffer_unordered(w.input(items.clone()), limit)),
            Box::pin(theirs::StreamExt::buffer_unordered(w.input(items.clone()), limit)));
    }

    // spec: none
    // futures-util 0.3.34, src/future/join_all.rs: up to 30 futures are all
    // polled on every wake-up, more go through `FuturesOrdered`.
    #[test]
    fn join_all_agrees(
        scripts in prop_oneof![
            prop::collection::vec(script(false), 0..8),
            prop::collection::vec(script(false), 28..34),
        ],
        wakes in prop::collection::vec(0..40usize, 0..20),
    ) {
        fn drive<F: Future<Output = Vec<usize>> + Unpin>(
            mut all: F, world: &World, wakes: &[usize],
        ) -> (Vec<Event>, Option<Vec<usize>>) {
            let (_task, waker) = Task::new();
            let mut cx = Context::from_waker(&waker);
            let mut out = None;
            for id in wakes.iter().copied().chain((0..400).map(|i| i % 40)) {
                if let Poll::Ready(v) = Pin::new(&mut all).poll(&mut cx) {
                    out = Some(v);
                    break;
                }
                world.log(Event::Pending);
                world.wake(id);
            }
            drop(all);
            (world.trace(), out)
        }
        let n = scripts.len();
        let w = World::default();
        let futures: Vec<_> = scripts.iter().map(|s| w.future(s.clone())).collect();
        let a = drive(ours::join_all(futures), &w, &wakes);
        let w = World::default();
        let futures: Vec<_> = scripts.iter().map(|s| w.future(s.clone())).collect();
        let b = drive(futures::future::join_all(futures), &w, &wakes);
        prop_assert_eq!(&a, &b);
        prop_assert_eq!(a.1, Some((0..n).collect::<Vec<_>>()));
    }
}
