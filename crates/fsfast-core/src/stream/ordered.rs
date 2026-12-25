//! [`FuturesOrdered`]: many futures on one task, outputs in the order in
//! which the futures were added.

use std::collections::VecDeque;
use std::fmt;
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use pin_project_lite::pin_project;

use super::{FuturesUnordered, Stream};

pin_project! {
    /// A future whose output carries its number.
    struct Numbered<F> {
        number: u64,
        #[pin]
        future: F,
    }
}

impl<F: Future> Future for Numbered<F> {
    type Output = (u64, F::Output);

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.project();
        this.future.poll(cx).map(|output| (*this.number, output))
    }
}

/// A queue of futures that run concurrently and yield their outputs in the
/// order in which they were added.
///
/// The futures are polled as in a [`FuturesUnordered`], with the same order,
/// fairness and panics. An output that is not next in line is kept until it
/// is. When the next output is already there, a poll returns it without
/// polling any future.
#[must_use = "streams do nothing unless polled"]
pub struct FuturesOrdered<F: Future> {
    running: FuturesUnordered<Numbered<F>>,
    /// Outputs from `next_out` on; `None` where the future is running.
    done: VecDeque<Option<F::Output>>,
    /// How many of `done` are there.
    waiting: usize,
    next_in: u64,
    next_out: u64,
}

/// Outputs are never pinned, and the futures are pinned on the heap.
impl<F: Future> Unpin for FuturesOrdered<F> {}

impl<F: Future> FuturesOrdered<F> {
    /// An empty queue.
    pub fn new() -> Self {
        FuturesOrdered {
            running: FuturesUnordered::new(),
            done: VecDeque::new(),
            waiting: 0,
            next_in: 0,
            next_out: 0,
        }
    }

    /// The number of futures whose output was not yielded yet: those that
    /// are running and those that wait for an earlier one.
    pub fn len(&self) -> usize {
        self.running.len() + self.waiting
    }

    /// Whether every output was yielded.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Add a future to the end of the queue. It is polled when the queue is
    /// polled next.
    pub fn push_back(&mut self, future: F) {
        self.running.push(Numbered {
            number: self.next_in,
            future,
        });
        self.next_in += 1;
    }

    /// Keep an output that is not next in line.
    fn keep(&mut self, number: u64, output: F::Output) {
        // At most the number of futures in the queue, so it fits.
        let i = (number - self.next_out) as usize;
        if self.done.len() <= i {
            self.done.resize_with(i + 1, || None);
        }
        if let Some(place) = self.done.get_mut(i) {
            *place = Some(output);
            self.waiting += 1;
        }
    }
}

impl<F: Future> Stream for FuturesOrdered<F> {
    type Item = F::Output;

    /// `Ready(None)` when the queue is empty. That is not final: after a
    /// push it yields again.
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<F::Output>> {
        let this = &mut *self;
        if let Some(Some(_)) = this.done.front() {
            this.waiting -= 1;
            this.next_out += 1;
            return Poll::Ready(this.done.pop_front().flatten());
        }
        loop {
            match ready!(Pin::new(&mut this.running).poll_next(cx)) {
                Some((number, output)) if number == this.next_out => {
                    // The place of this output, if a later one is there.
                    this.done.pop_front();
                    this.next_out += 1;
                    return Poll::Ready(Some(output));
                }
                Some((number, output)) => this.keep(number, output),
                // A future that panicked is missing for good.
                None if this.waiting > 0 => {
                    while let Some(output) = this.done.pop_front() {
                        this.next_out += 1;
                        if output.is_some() {
                            this.waiting -= 1;
                            return Poll::Ready(output);
                        }
                    }
                }
                None => return Poll::Ready(None),
            }
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.len(), Some(self.len()))
    }
}

impl<F: Future> Default for FuturesOrdered<F> {
    fn default() -> Self {
        Self::new()
    }
}

impl<F: Future> fmt::Debug for FuturesOrdered<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FuturesOrdered")
            .field("running", &self.running.len())
            .field("waiting", &self.waiting)
            .finish_non_exhaustive()
    }
}

impl<F: Future> FromIterator<F> for FuturesOrdered<F> {
    fn from_iter<I: IntoIterator<Item = F>>(futures: I) -> Self {
        let mut queue = Self::new();
        for future in futures {
            queue.push_back(future);
        }
        queue
    }
}
