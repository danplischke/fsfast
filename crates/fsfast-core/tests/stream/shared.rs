//! `Shared`: one future for several tasks.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use fsfast_core::stream::{BoxFuture, FutureExt, Shared, block_on};
use proptest::prelude::*;

use crate::harness::{Event, Script, Step, Task, World};

#[derive(Clone, Debug)]
enum Op {
    Clone(usize),
    Poll(usize),
    Peek(usize),
    Drop(usize),
    Wake,
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        2 => (0..6usize).prop_map(Op::Clone),
        5 => (0..6usize).prop_map(Op::Poll),
        1 => (0..6usize).prop_map(Op::Peek),
        1 => (0..6usize).prop_map(Op::Drop),
        3 => Just(Op::Wake),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 2000, failure_persistence: None, ..ProptestConfig::default() })]

    // spec: none
    // futures-util 0.3.34, src/future/future/shared.rs: when the future is
    // polled and dropped, and what each clone sees. And std,
    // core/src/task/poll.rs: a clone that got `Pending` is woken.
    #[test]
    fn shared_futures_agree(steps in 0..4usize, ops in prop::collection::vec(op(), 0..40)) {
        macro_rules! run {
            ($shared:path, $strict:expr) => {{
                let world = World::default();
                let keep = Step { keep: true, ..Step::default() };
                let future = world.future(Script { steps: vec![keep; steps], ..Script::default() });
                let mut clones = vec![(Some($shared(future)), Task::new())];
                let mut seen = Vec::new();
                for op in &ops {
                    match op {
                        Op::Clone(i) => {
                            let copy = clones.get(*i).and_then(|(c, _)| c.clone());
                            if clones.len() < 6 && copy.is_some() {
                                clones.push((copy, Task::new()));
                            }
                        }
                        Op::Poll(i) => {
                            if let Some((slot @ Some(_), (task, waker))) = clones.get_mut(*i) {
                                task.reset();
                                let f = Pin::new(slot.as_mut().unwrap());
                                let poll = f.poll(&mut Context::from_waker(waker));
                                seen.push(format!("poll {i} {poll:?}"));
                                if poll.is_ready() {
                                    *slot = None;
                                }
                            }
                        }
                        Op::Peek(i) => {
                            if let Some((Some(c), _)) = clones.get(*i) {
                                seen.push(format!("peek {i} {:?}", c.peek()));
                            }
                        }
                        Op::Drop(i) => {
                            if let Some((c, _)) = clones.get_mut(*i) {
                                *c = None;
                            }
                        }
                        Op::Wake => world.wake(0),
                    }
                    seen.push(format!("{} polls, {} alive", world.polls(), world.alive()));
                }
                // To the end, polling only who was woken or never polled.
                if $strict {
                    let mut waiting: Vec<_> = clones.into_iter()
                        .filter_map(|(c, t)| Some((c?, t, true))).collect();
                    for _ in 0..200 {
                        waiting.retain_mut(|(c, (task, waker), first)| {
                            if !std::mem::take(first) && task.wakes() == 0 {
                                return true;
                            }
                            task.reset();
                            Pin::new(c).poll(&mut Context::from_waker(waker)).is_pending()
                        });
                        world.wake(0);
                    }
                    assert!(waiting.is_empty(), "{} clones hang", waiting.len());
                }
                (seen, world.trace().iter().filter(|e| matches!(e, Event::Dropped(_))).count())
            }};
        }
        let (ours, dropped) = run!(FutureExt::shared, true);
        let (theirs, _) = run!(futures::FutureExt::shared, false);
        prop_assert_eq!(ours, theirs);
        prop_assert_eq!(dropped, 1);
    }
}

/// A future whose first poll runs `inside` with a clone of itself.
type Inside = Box<dyn FnMut(&mut Context<'_>) -> Poll<u32> + Send>;

// spec: none
// std, core/src/task/poll.rs, `Pending`: "the function *must* also ensure
// that the current task is scheduled to be awoken when progress can be made".
// The future wakes itself, then another clone comes while it is still being
// polled, then the clone that polls it goes away. The wake-up was before the
// newcomer, so somebody has to tell it. (The futures crate 0.3.34 leaves it
// waiting for ever; seen here without threads, by polling from inside.)
#[test]
fn a_clone_that_comes_during_a_poll_is_not_forgotten() {
    fn scenario<S: Future<Output = u32> + Clone + Unpin + Send + 'static>(
        share: impl FnOnce(BoxFuture<'static, u32>) -> S,
    ) -> usize {
        let other: Arc<Mutex<Option<S>>> = Arc::default();
        let (task, waker) = Task::new();
        let mut inside: Inside = Box::new({
            let other = other.clone();
            move |cx| {
                cx.waker().wake_by_ref();
                let mut other = other.lock().unwrap();
                let other = Pin::new(other.as_mut().unwrap());
                assert!(other.poll(&mut Context::from_waker(&waker)).is_pending());
                Poll::Pending
            }
        });
        let mut first = share(Box::pin(std::future::poll_fn(move |cx| inside(cx))));
        *other.lock().unwrap() = Some(first.clone());
        let (_, waker) = Task::new();
        let poll = Pin::new(&mut first).poll(&mut Context::from_waker(&waker));
        assert!(poll.is_pending());
        drop(first);
        let wakes = task.wakes();
        // Break the cycle.
        let last = other.lock().unwrap().take();
        drop(last);
        wakes
    }
    assert_eq!(scenario(FutureExt::shared), 1);
    assert_eq!(scenario(futures::FutureExt::shared), 0, "the crate changed");
}

// spec: none
// std, core/src/task/poll.rs, `Pending`, as above: the future is ready at a
// poll nobody was woken for. The clones that wait have to hear of it.
#[test]
fn the_output_wakes_the_clones_that_wait() {
    let mut polls = 0;
    let mut a = std::future::poll_fn(move |_| {
        polls += 1;
        if polls == 2 {
            Poll::Ready(5)
        } else {
            Poll::Pending
        }
    })
    .shared();
    let mut b = a.clone();
    let (first, first_waker) = Task::new();
    let (second, second_waker) = Task::new();
    let poll = |f: &mut Shared<_>, w| Pin::new(f).poll(&mut Context::from_waker(w));
    assert!(poll(&mut a, &first_waker).is_pending());
    assert_eq!(poll(&mut b, &second_waker), Poll::Ready(5));
    assert_eq!((first.wakes(), second.wakes()), (1, 0));
    assert_eq!(poll(&mut a, &first_waker), Poll::Ready(5));
}

// spec: none
// Documented on `Shared`: a panic reaches every clone, and nobody hangs.
#[test]
fn a_panic_reaches_every_clone() {
    let world = World::default();
    let step = |panic| Step {
        keep: true,
        panic,
        ..Step::default()
    };
    let mut a = world
        .future(Script {
            steps: vec![step(false), step(true)],
            ..Script::default()
        })
        .shared();
    let mut b = a.clone();
    let (task, waker) = Task::new();
    let mut cx = Context::from_waker(&waker);
    assert!(Pin::new(&mut b).poll(&mut cx).is_pending());
    task.reset();
    let poll = |f: &mut Shared<_>| {
        let cx = &mut Context::from_waker(std::task::Waker::noop());
        catch_unwind(AssertUnwindSafe(|| Pin::new(f).poll(cx))).is_err()
    };
    assert!(poll(&mut a));
    assert_eq!(task.wakes(), 1);
    assert!(poll(&mut b));
    assert!(poll(&mut a));
    assert!(catch_unwind(AssertUnwindSafe(|| b.peek().is_some())).is_err());
    assert_eq!(world.alive(), 0);
}

// spec: none
// Clones on many threads (std: a waker "may be invoked from any thread").
#[test]
fn clones_on_many_threads_all_finish() {
    for _ in 0..200 {
        let (tx, rx) = tokio::sync::oneshot::channel::<u32>();
        let shared = async move {
            for _ in 0..5 {
                tokio::task::yield_now().await;
            }
            rx.await.unwrap()
        }
        .boxed()
        .shared();
        let threads: Vec<_> = (0..4)
            .map(|_| {
                let mine = shared.clone();
                std::thread::spawn(move || block_on(mine))
            })
            .collect();
        std::thread::yield_now();
        tx.send(9).unwrap();
        for t in threads {
            assert_eq!(t.join().unwrap(), 9);
        }
        assert_eq!(shared.peek(), Some(&9));
    }
}
