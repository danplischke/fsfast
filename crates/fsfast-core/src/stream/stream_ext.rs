//! The methods of streams.

use std::pin::Pin;
use std::task::{Context, Poll, ready};

use pin_project_lite::pin_project;

use super::{BoxStream, BufferUnordered, Buffered, Stream};

/// Methods of every [`Stream`].
pub trait StreamExt: Stream {
    /// The next item, or `None` at the end. Dropping the future loses
    /// nothing: the stream keeps its place.
    fn next(&mut self) -> Next<'_, Self>
    where
        Self: Unpin,
    {
        Next { stream: self }
    }

    /// A stream of `f` applied to each item.
    fn map<T, F: FnMut(Self::Item) -> T>(self, f: F) -> Map<Self, F>
    where
        Self: Sized,
    {
        Map { stream: self, f }
    }

    /// Run the futures of this stream, up to `limit` at a time, and yield
    /// their outputs **in the order of the stream**.
    ///
    /// Each poll first takes futures from the stream, in order, until
    /// `limit` are in the queue, and then polls the ones that are new or
    /// woken ([`FuturesOrdered`](super::FuturesOrdered)). An output that
    /// waits for an earlier one counts towards the limit, so one slow future
    /// holds back the start of later ones. Nothing runs between two polls:
    /// while the caller works on an item, no new future starts.
    ///
    /// A `limit` of 0 counts as 1.
    fn buffered(self, limit: usize) -> Buffered<Self>
    where
        Self: Sized,
        Self::Item: Future,
    {
        Buffered::new(self, limit)
    }

    /// Run the futures of this stream, up to `limit` at a time, and yield
    /// their outputs **as they complete**.
    ///
    /// Futures start in the order of the stream, as in
    /// [`StreamExt::buffered`], and run as in a
    /// [`FuturesUnordered`](super::FuturesUnordered).
    ///
    /// A `limit` of 0 counts as 1.
    fn buffer_unordered(self, limit: usize) -> BufferUnordered<Self>
    where
        Self: Sized,
        Self::Item: Future,
    {
        BufferUnordered::new(self, limit)
    }

    /// All items, in a collection.
    fn collect<C: Default + Extend<Self::Item>>(self) -> Collect<Self, C>
    where
        Self: Sized,
    {
        Collect {
            stream: self,
            items: C::default(),
        }
    }

    /// The stream in a box, its type erased.
    fn boxed<'a>(self) -> BoxStream<'a, Self::Item>
    where
        Self: Sized + Send + 'a,
    {
        Box::pin(self)
    }
}

impl<S: Stream + ?Sized> StreamExt for S {}

/// Methods of streams of results.
pub trait TryStreamExt: Stream<Item = Result<Self::Ok, Self::Error>> {
    /// The value of a good item.
    type Ok;
    /// The error of a bad one.
    type Error;

    /// The values of all items in a collection, or the first error. At an
    /// error the stream is dropped with what still runs in it as soon as the
    /// returned future is.
    fn try_collect<C: Default + Extend<Self::Ok>>(self) -> TryCollect<Self, C>
    where
        Self: Sized,
    {
        TryCollect {
            stream: self,
            items: C::default(),
        }
    }

    /// Replace each value by the output of `f`, or leave it out if that is
    /// `None`. The futures of `f` run one after the other. Errors, of the
    /// stream and of `f`, are items.
    fn try_filter_map<T, F, Fut>(self, f: F) -> TryFilterMap<Self, F, Fut>
    where
        Self: Sized,
        F: FnMut(Self::Ok) -> Fut,
        Fut: Future<Output = Result<Option<T>, Self::Error>>,
    {
        TryFilterMap {
            stream: self,
            f,
            running: None,
        }
    }
}

impl<S: Stream<Item = Result<T, E>> + ?Sized, T, E> TryStreamExt for S {
    type Ok = T;
    type Error = E;
}

/// The future of [`StreamExt::next`].
#[derive(Debug)]
#[must_use = "futures do nothing unless awaited"]
pub struct Next<'a, S: ?Sized> {
    stream: &'a mut S,
}

/// Only a stream that can be moved gets here.
impl<S: Unpin + ?Sized> Unpin for Next<'_, S> {}

impl<S: Stream + Unpin + ?Sized> Future for Next<'_, S> {
    type Output = Option<S::Item>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        Pin::new(&mut *self.stream).poll_next(cx)
    }
}

pin_project! {
    /// The stream of [`StreamExt::map`].
    #[must_use = "streams do nothing unless polled"]
    pub struct Map<S, F> {
        #[pin]
        stream: S,
        f: F,
    }
}

impl<S: Stream, T, F: FnMut(S::Item) -> T> Stream for Map<S, F> {
    type Item = T;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<T>> {
        let this = self.project();
        this.stream.poll_next(cx).map(|item| item.map(this.f))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.stream.size_hint()
    }
}

pin_project! {
    /// The future of [`StreamExt::collect`].
    #[must_use = "futures do nothing unless awaited"]
    pub struct Collect<S, C> {
        #[pin]
        stream: S,
        items: C,
    }
}

impl<S: Stream, C: Default + Extend<S::Item>> Future for Collect<S, C> {
    type Output = C;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<C> {
        let mut this = self.project();
        while let Some(item) = ready!(this.stream.as_mut().poll_next(cx)) {
            this.items.extend(Some(item));
        }
        Poll::Ready(std::mem::take(this.items))
    }
}

pin_project! {
    /// The future of [`TryStreamExt::try_collect`].
    #[must_use = "futures do nothing unless awaited"]
    pub struct TryCollect<S, C> {
        #[pin]
        stream: S,
        items: C,
    }
}

impl<S, T, E, C> Future for TryCollect<S, C>
where
    S: Stream<Item = Result<T, E>>,
    C: Default + Extend<T>,
{
    type Output = Result<C, E>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<C, E>> {
        let mut this = self.project();
        while let Some(item) = ready!(this.stream.as_mut().poll_next(cx)?) {
            this.items.extend(Some(item));
        }
        Poll::Ready(Ok(std::mem::take(this.items)))
    }
}

pin_project! {
    /// The stream of [`TryStreamExt::try_filter_map`].
    #[must_use = "streams do nothing unless polled"]
    pub struct TryFilterMap<S, F, Fut> {
        #[pin]
        stream: S,
        f: F,
        #[pin]
        running: Option<Fut>,
    }
}

impl<S, V, E, T, F, Fut> Stream for TryFilterMap<S, F, Fut>
where
    S: Stream<Item = Result<V, E>>,
    F: FnMut(V) -> Fut,
    Fut: Future<Output = Result<Option<T>, E>>,
{
    type Item = Result<T, E>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<T, E>>> {
        let mut this = self.project();
        loop {
            if let Some(running) = this.running.as_mut().as_pin_mut() {
                let output = ready!(running.poll(cx));
                this.running.set(None);
                if let Some(item) = output.transpose() {
                    return Poll::Ready(Some(item));
                }
            }
            match ready!(this.stream.as_mut().poll_next(cx)?) {
                Some(value) => this.running.set(Some((this.f)(value))),
                None => return Poll::Ready(None),
            }
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let running = usize::from(self.running.is_some());
        let high = self.stream.size_hint().1;
        (0, high.and_then(|h| h.checked_add(running)))
    }
}
