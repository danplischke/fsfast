//! Scripted futures and a scripted input stream, for both libraries.

use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Wake, Waker};

/// What happened, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// The input stream was polled.
    Input,
    /// Future `.0` was polled.
    Polled(usize),
    /// Future `.0` was dropped.
    Dropped(usize),
    /// The stream returned this.
    Item(usize),
    End,
    Pending,
    Panicked,
    /// The size hint after a poll, a push or a wake-up.
    Hint(usize, Option<usize>),
}

/// How one poll of a scripted future goes.
#[derive(Clone, Debug, Default)]
pub struct Step {
    /// Keep a clone of the waker, so that it can be woken from outside.
    pub keep: bool,
    /// Wake itself this often, before it returns.
    pub wake_self: usize,
    /// Wake everything this other future ever kept.
    pub wake_other: Option<usize>,
    /// Panic instead of returning.
    pub panic: bool,
}

/// `Pending` once per step, then ready.
#[derive(Clone, Debug, Default)]
pub struct Script {
    pub steps: Vec<Step>,
    /// Wake itself in the poll that returns the output. What that queued is
    /// out of date at once.
    pub wake_when_ready: bool,
    /// Wake itself with every kept waker while it is dropped.
    pub wake_in_drop: bool,
}

#[derive(Default)]
struct Inside {
    trace: Vec<Event>,
    /// Every waker each future kept, old ones too.
    kept: Vec<Vec<Waker>>,
    input: Vec<Waker>,
    /// Woken since its last poll began.
    woken: Vec<bool>,
    alive: Vec<bool>,
}

/// What the scripts of one run share.
#[derive(Clone, Default)]
pub struct World(Arc<Mutex<Inside>>);

impl World {
    pub fn log(&self, event: Event) {
        self.0.lock().unwrap().trace.push(event);
    }

    pub fn trace(&self) -> Vec<Event> {
        self.0.lock().unwrap().trace.clone()
    }

    pub fn last(&self) -> Option<Event> {
        self.0.lock().unwrap().trace.last().copied()
    }

    pub fn polls(&self) -> usize {
        let polled = |e: &&Event| matches!(e, Event::Polled(_));
        self.0.lock().unwrap().trace.iter().filter(polled).count()
    }

    pub fn future(&self, script: Script) -> Scripted {
        let mut w = self.0.lock().unwrap();
        w.kept.push(Vec::new());
        w.woken.push(false);
        w.alive.push(true);
        Scripted {
            id: w.kept.len() - 1,
            steps: script.steps.into_iter(),
            wake_when_ready: script.wake_when_ready,
            wake_in_drop: script.wake_in_drop,
            world: self.clone(),
        }
    }

    pub fn input(&self, items: Vec<(usize, Script)>) -> Input {
        Input {
            items: items.into_iter().collect(),
            world: self.clone(),
            ended: false,
        }
    }

    /// Wake with every waker future `id` ever kept.
    pub fn wake(&self, id: usize) {
        let kept = {
            let mut w = self.0.lock().unwrap();
            let Some(kept) = w.kept.get(id).cloned() else {
                return;
            };
            if !kept.is_empty() {
                w.woken[id] = true;
            }
            kept
        };
        for (i, waker) in kept.into_iter().enumerate() {
            // Both ways to wake.
            if i % 2 == 0 {
                waker.wake();
            } else {
                waker.wake_by_ref();
            }
        }
    }

    pub fn wake_input(&self) {
        let kept = std::mem::take(&mut self.0.lock().unwrap().input);
        kept.into_iter().for_each(Waker::wake);
    }

    /// Drop the wakers future `id` kept.
    pub fn forget(&self, id: usize) {
        let mut w = self.0.lock().unwrap();
        let gone = w.kept.get_mut(id).map(std::mem::take);
        drop(w);
        drop(gone);
    }

    /// Whether a future asked to be polled since it was last. Not the input:
    /// it is left alone while the limit is reached, and it wakes the task
    /// itself.
    pub fn work_left(&self) -> bool {
        let w = self.0.lock().unwrap();
        w.woken.iter().zip(&w.alive).any(|(w, a)| *w && *a)
    }

    pub fn alive(&self) -> usize {
        self.0.lock().unwrap().alive.iter().filter(|a| **a).count()
    }
}

pub struct Scripted {
    pub id: usize,
    steps: std::vec::IntoIter<Step>,
    wake_when_ready: bool,
    wake_in_drop: bool,
    world: World,
}

impl Future for Scripted {
    type Output = usize;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<usize> {
        let id = self.id;
        self.world.log(Event::Polled(id));
        self.world.0.lock().unwrap().woken[id] = false;
        let Some(step) = self.steps.next() else {
            if self.wake_when_ready {
                cx.waker().wake_by_ref();
            }
            return Poll::Ready(id);
        };
        if step.keep {
            let mut w = self.world.0.lock().unwrap();
            w.kept[id].push(cx.waker().clone());
        }
        for _ in 0..step.wake_self {
            self.world.0.lock().unwrap().woken[id] = true;
            cx.waker().wake_by_ref();
        }
        if let Some(other) = step.wake_other {
            self.world.wake(other);
        }
        if step.panic {
            // Not `panic!`: that would print through the hook.
            std::panic::resume_unwind(Box::new("scripted"));
        }
        Poll::Pending
    }
}

impl Drop for Scripted {
    fn drop(&mut self) {
        self.world.log(Event::Dropped(self.id));
        if self.wake_in_drop {
            self.world.wake(self.id);
        }
        self.world.0.lock().unwrap().alive[self.id] = false;
    }
}

/// A stream of scripted futures, each after a number of `Pending`s.
pub struct Input {
    items: std::collections::VecDeque<(usize, Script)>,
    world: World,
    ended: bool,
}

impl Input {
    fn next(&mut self, cx: &mut Context<'_>) -> Poll<Option<Scripted>> {
        self.world.log(Event::Input);
        assert!(!self.ended, "the input was polled after its end");
        match self.items.front_mut() {
            None => {
                self.ended = true;
                Poll::Ready(None)
            }
            Some((0, _)) => {
                let (_, script) = self.items.pop_front().unwrap();
                Poll::Ready(Some(self.world.future(script)))
            }
            Some((delay, _)) => {
                *delay -= 1;
                let waker = cx.waker().clone();
                self.world.0.lock().unwrap().input.push(waker);
                Poll::Pending
            }
        }
    }

    fn hint(&self) -> (usize, Option<usize>) {
        (self.items.len(), Some(self.items.len()))
    }
}

impl fsfast_core::stream::Stream for Input {
    type Item = Scripted;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Scripted>> {
        self.next(cx)
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.hint()
    }
}

impl futures::Stream for Input {
    type Item = Scripted;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Scripted>> {
        self.next(cx)
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.hint()
    }
}

/// A task that counts how often it is woken.
#[derive(Default)]
pub struct Task(AtomicUsize);

impl Task {
    pub fn new() -> (Arc<Task>, Waker) {
        let task = Arc::new(Task::default());
        (task.clone(), Waker::from(task))
    }

    pub fn wakes(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }

    pub fn reset(&self) {
        self.0.store(0, Ordering::SeqCst);
    }
}

impl Wake for Task {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}
