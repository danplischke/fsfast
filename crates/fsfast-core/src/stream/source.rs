//! Streams made from an iterator, a future or a function.

use std::pin::Pin;
use std::task::{Context, Poll, ready};

use pin_project_lite::pin_project;

use super::Stream;

/// The stream of [`iter()`].
#[derive(Clone, Debug)]
#[must_use = "streams do nothing unless polled"]
pub struct Iter<I> {
    iter: I,
}

/// A stream of the items of an iterator, always ready.
pub fn iter<I: IntoIterator>(items: I) -> Iter<I::IntoIter> {
    Iter {
        iter: items.into_iter(),
    }
}

/// The iterator is never pinned.
impl<I> Unpin for Iter<I> {}

impl<I: Iterator> Stream for Iter<I> {
    type Item = I::Item;

    fn poll_next(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<I::Item>> {
        Poll::Ready(self.iter.next())
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.iter.size_hint()
    }
}

pin_project! {
    /// The stream of [`once`].
    #[derive(Debug)]
    #[must_use = "streams do nothing unless polled"]
    pub struct Once<F> {
        #[pin]
        future: Option<F>,
    }
}

/// A stream of one item: the output of `future`.
pub fn once<F: Future>(future: F) -> Once<F> {
    Once {
        future: Some(future),
    }
}

impl<F: Future> Stream for Once<F> {
    type Item = F::Output;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<F::Output>> {
        let mut future = self.project().future;
        let Some(running) = future.as_mut().as_pin_mut() else {
            return Poll::Ready(None);
        };
        let output = ready!(running.poll(cx));
        future.set(None);
        Poll::Ready(Some(output))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let left = usize::from(self.future.is_some());
        (left, Some(left))
    }
}

pin_project! {
    /// The stream of [`unfold`].
    #[must_use = "streams do nothing unless polled"]
    pub struct Unfold<T, F, Fut> {
        step: F,
        // The state between two steps. Neither it nor a future: ended.
        state: Option<T>,
        #[pin]
        future: Option<Fut>,
    }
}

/// A stream made by calling `step` with a state again and again. Each future
/// it returns gives an item and the next state, or `None` to end the stream.
pub fn unfold<T, F, Fut, Item>(state: T, step: F) -> Unfold<T, F, Fut>
where
    F: FnMut(T) -> Fut,
    Fut: Future<Output = Option<(Item, T)>>,
{
    Unfold {
        step,
        state: Some(state),
        future: None,
    }
}

impl<T, F, Fut, Item> Stream for Unfold<T, F, Fut>
where
    F: FnMut(T) -> Fut,
    Fut: Future<Output = Option<(Item, T)>>,
{
    type Item = Item;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Item>> {
        let mut this = self.project();
        if let Some(state) = this.state.take() {
            this.future.set(Some((this.step)(state)));
        }
        let Some(running) = this.future.as_mut().as_pin_mut() else {
            return Poll::Ready(None);
        };
        let next = ready!(running.poll(cx));
        this.future.set(None);
        Poll::Ready(next.map(|(item, state)| {
            *this.state = Some(state);
            item
        }))
    }
}
