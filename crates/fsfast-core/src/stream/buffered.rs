//! [`Buffered`] and [`BufferUnordered`]: run the futures of a stream, a
//! limited number at a time.

// `pin_project!` writes `Self { field: field }`. Used inside a macro of this
// file it looks like our code to clippy 1.101.
#![allow(clippy::redundant_field_names)]

use std::pin::Pin;
use std::task::{Context, Poll};

use pin_project_lite::pin_project;

use super::{FuturesOrdered, FuturesUnordered, Stream};

pin_project! {
    /// A stream that is not polled again after its end.
    struct Input<S> {
        #[pin]
        stream: S,
        ended: bool,
    }
}

impl<S: Stream> Input<S> {
    /// The next item, or `None` if there is none now.
    fn next_now(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Option<S::Item> {
        let this = self.project();
        if *this.ended {
            return None;
        }
        match this.stream.poll_next(cx) {
            Poll::Ready(Some(item)) => Some(item),
            Poll::Ready(None) => {
                *this.ended = true;
                None
            }
            Poll::Pending => None,
        }
    }

    /// The hint for this stream's items and `running` futures.
    fn size_hint(&self, running: usize) -> (usize, Option<usize>) {
        let (low, high) = if self.ended {
            (0, Some(0))
        } else {
            self.stream.size_hint()
        };
        (
            low.saturating_add(running),
            high.and_then(|h| h.checked_add(running)),
        )
    }
}

macro_rules! buffered {
    ($(#[$doc:meta])* $name:ident, $set:ident, $push:ident) => {
        pin_project! {
            $(#[$doc])*
            #[must_use = "streams do nothing unless polled"]
            pub struct $name<S: Stream> where S::Item: Future {
                #[pin]
                input: Input<S>,
                running: $set<S::Item>,
                limit: usize,
            }
        }

        impl<S: Stream> $name<S>
        where
            S::Item: Future,
        {
            pub(super) fn new(stream: S, limit: usize) -> Self {
                $name {
                    input: Input {
                        stream,
                        ended: false,
                    },
                    running: $set::new(),
                    // With a limit of 0 no future could ever start, and
                    // `Pending` would be returned with nobody to wake the
                    // task, which `Stream::poll_next` does not allow.
                    limit: limit.max(1),
                }
            }
        }

        impl<S: Stream> Stream for $name<S>
        where
            S::Item: Future,
        {
            type Item = <S::Item as Future>::Output;

            fn poll_next(
                self: Pin<&mut Self>,
                cx: &mut Context<'_>,
            ) -> Poll<Option<Self::Item>> {
                let mut this = self.project();
                while this.running.len() < *this.limit {
                    match this.input.as_mut().next_now(cx) {
                        Some(future) => this.running.$push(future),
                        None => break,
                    }
                }
                match Pin::new(this.running).poll_next(cx) {
                    // Nothing runs, but the stream may have more. It has
                    // returned `Pending`, so it wakes the task.
                    Poll::Ready(None) if !this.input.ended => Poll::Pending,
                    next => next,
                }
            }

            fn size_hint(&self) -> (usize, Option<usize>) {
                self.input.size_hint(self.running.len())
            }
        }
    };
}

buffered! {
    /// The stream of [`StreamExt::buffered`](super::StreamExt::buffered).
    Buffered, FuturesOrdered, push_back
}

buffered! {
    /// The stream of
    /// [`StreamExt::buffer_unordered`](super::StreamExt::buffer_unordered).
    BufferUnordered, FuturesUnordered, push
}
