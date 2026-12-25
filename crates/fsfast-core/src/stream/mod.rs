//! Streams, and the combinators over streams and futures that fsfast uses.
//!
//! This module replaces the `futures` crate (docs/phases/dependencies-plan.md,
//! step 2.2): the names are the same and so is the behaviour, including the
//! order in which futures are polled, which the simulator and seeded tests
//! depend on. It holds what std and tokio lack. For the rest use
//! `tokio::join!`, `tokio::try_join!` and `tokio::select!` (with `biased;`
//! where the order of polling matters: `join!` rotates it by default),
//! [`std::future::poll_fn`], [`std::future::pending`] and
//! [`std::task::Waker::noop`].
//!
//! | | |
//! |---|---|
//! | Many futures, limited concurrency | [`StreamExt::buffered`] (outputs in order), [`StreamExt::buffer_unordered`] (as they complete) |
//! | A set that grows while it runs | [`FuturesUnordered`], [`FuturesOrdered`] |
//! | All outputs of a few futures | [`join_all`] |
//! | Making a stream | [`iter()`], [`once`], [`unfold`] |
//! | One future for several tasks | [`FutureExt::shared`] |
//! | Without an executor | [`block_on`], [`FutureExt::now_or_never`] |

#![forbid(unsafe_code)]
#![deny(
    missing_docs,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing
)]

use std::ops::DerefMut;
use std::pin::Pin;
use std::task::{Context, Poll};

mod buffered;
mod future;
mod ordered;
mod ready;
mod shared;
mod slab;
mod source;
mod stream_ext;
mod unordered;

pub use buffered::{BufferUnordered, Buffered};
pub use future::{BoxFuture, CatchUnwind, FutureExt, JoinAll, block_on, join_all};
pub use ordered::FuturesOrdered;
pub use shared::Shared;
pub use source::{Iter, Once, Unfold, iter, once, unfold};
pub use stream_ext::{Collect, Map, Next, StreamExt, TryCollect, TryFilterMap, TryStreamExt};
pub use unordered::FuturesUnordered;

/// A boxed stream that can be sent to another thread.
pub type BoxStream<'a, T> = Pin<Box<dyn Stream<Item = T> + Send + 'a>>;

/// A sequence of values that arrive over time.
///
/// The contract is that of the trait of the same name in the `futures`
/// crate:
///
/// * [`Poll::Pending`]: the next value is not there yet, and the task of
///   the most recent `poll_next` is woken when it may be.
/// * `Poll::Ready(Some(value))`: a value. Nothing is promised about
///   wake-ups; the caller polls again when it wants the next one.
/// * `Poll::Ready(None)`: the end. What a further `poll_next` does is up to
///   the stream. **Every stream of this module returns `Ready(None)` again**
///   if the streams and iterators it is made from do.
#[must_use = "streams do nothing unless polled"]
pub trait Stream {
    /// The values.
    type Item;

    /// Try to take the next value.
    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>>;

    /// How many values are left: at least the first number, at most the
    /// second if there is one. A hint for reserving memory; code must not
    /// break when it is wrong.
    fn size_hint(&self) -> (usize, Option<usize>) {
        (0, None)
    }
}

impl<S: Stream + Unpin + ?Sized> Stream for &mut S {
    type Item = S::Item;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<S::Item>> {
        Pin::new(&mut **self).poll_next(cx)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (**self).size_hint()
    }
}

impl<P> Stream for Pin<P>
where
    P: DerefMut + Unpin,
    P::Target: Stream,
{
    type Item = <P::Target as Stream>::Item;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.get_mut().as_mut().poll_next(cx)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (**self).size_hint()
    }
}
