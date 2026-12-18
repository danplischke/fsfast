//! The parts of a ranged read that every object-store backend does the same
//! way: asking again after a short answer, splitting a large read into
//! concurrent parts, choosing the first request of a `read_range`, and
//! assembling its result.
//!
//! The backends keep what differs: how one ranged request is built, pinned
//! and checked.

use std::future::Future;
use std::sync::Arc;

use bytes::Bytes;
use fsfast_core::{ByteRange, Error, ErrorKind, ReadHandle, Result};

use crate::budget::MemoryBudget;
use crate::parallel::read_parallel_into;

/// How often a read asks again when the server answers with fewer bytes
/// than requested.
const SHORT_READ_ATTEMPTS: usize = 8;

/// One object that serves ranged requests into caller memory.
pub trait RangeSource: Sync {
    /// The object's size when it was opened.
    fn size(&self) -> u64;
    /// The path for error messages.
    fn path(&self) -> &str;
    /// What the backend calls it in error messages (`"object"`, `"blob"`).
    fn noun(&self) -> &'static str;
    /// One ranged request for `range` (always `Bounded`), received straight
    /// into `dst` (`dst.len()` is the range's length). Returns the number
    /// of bytes received, which may be fewer.
    fn get_range_into<'a>(
        &'a self,
        range: ByteRange,
        dst: &'a mut [u8],
    ) -> impl Future<Output = Result<usize>> + Send + 'a;
}

/// `ReadHandle::read_at_into` of a single-request reader: clamp to the
/// size, and ask again (a bounded number of times) while the server answers
/// short. An empty answer inside the object is a protocol error: the object
/// is shorter than it was when opened.
pub async fn read_at_into_retrying<S: RangeSource>(
    src: &S,
    offset: u64,
    dst: &mut [u8],
) -> Result<usize> {
    let size = src.size();
    let end = offset.saturating_add(dst.len() as u64).min(size);
    if offset >= end {
        return Ok(0);
    }
    let want = (end - offset) as usize;
    let mut done = 0usize;
    for _ in 0..SHORT_READ_ATTEMPTS {
        let pos = offset + done as u64;
        let Some(rest) = dst.get_mut(done..want) else {
            break;
        };
        let got = src
            .get_range_into(ByteRange::Bounded { start: pos, end }, rest)
            .await?;
        if got == 0 {
            return Err(Error::new(
                ErrorKind::Protocol,
                format!(
                    "{} ended at {pos} bytes, but it had {size} bytes when it was opened",
                    src.noun()
                ),
            )
            .with_path(src.path()));
        }
        done += got;
        if done >= want {
            return Ok(want);
        }
    }
    Err(Error::protocol("server keeps returning short ranges").with_path(src.path()))
}

/// `ReadHandle::read_at_into` of a handle over a single-request reader
/// `inner`: one request for reads up to two parts, concurrent parts
/// received straight into `dst` above that.
pub async fn read_into_split(
    inner: &Arc<dyn ReadHandle>,
    offset: u64,
    dst: &mut [u8],
    part: usize,
    concurrency: usize,
    budget: Option<&MemoryBudget>,
) -> Result<usize> {
    let part = part.max(1);
    let end = offset.saturating_add(dst.len() as u64).min(inner.size());
    if offset >= end {
        return Ok(0);
    }
    let n = (end - offset) as usize;
    let Some(dst) = dst.get_mut(..n) else {
        return Ok(0);
    };
    if n <= part.saturating_mul(2) {
        return inner.read_at_into(offset, dst).await;
    }
    read_parallel_into(inner, offset, dst, part, concurrency, budget).await
}

/// The first request of a `read_range` that has no metadata yet: the whole
/// range when it is at most two parts, else its first part. `None` when one
/// request cannot both answer and describe the object (an empty range; a
/// suffix that is empty, longer than two parts, or not allowed because the
/// service has no suffix ranges): the caller opens a handle instead.
pub fn first_window(range: ByteRange, part: u64, suffix: bool) -> Option<ByteRange> {
    let part = part.max(1);
    let single = part.saturating_mul(2);
    match range {
        ByteRange::Bounded { start, end } if end <= start => None,
        ByteRange::Bounded { start, end } if end - start <= single => Some(range),
        ByteRange::Bounded { start, .. } | ByteRange::From(start) => Some(ByteRange::Bounded {
            start,
            end: start.saturating_add(part),
        }),
        ByteRange::Full => Some(ByteRange::Bounded {
            start: 0,
            end: part,
        }),
        ByteRange::Suffix(n) if suffix && n > 0 && n <= single => Some(range),
        ByteRange::Suffix(_) => None,
    }
}

/// The result of a read whose first bytes (`head`) already arrived and
/// whose rest is received straight into the same allocation.
#[derive(Debug)]
pub struct Assembly {
    buf: Vec<u8>,
    head: usize,
}

impl Assembly {
    /// A buffer of `head` followed by room for `rest` more bytes. Fails
    /// (instead of aborting the process) when it cannot be allocated.
    pub fn new(head: &[u8], rest: usize, path: &str) -> Result<Self> {
        let len = head.len().saturating_add(rest);
        let mut buf = Vec::new();
        buf.try_reserve_exact(len).map_err(|_| {
            Error::new(ErrorKind::Io, format!("cannot allocate {len} bytes")).with_path(path)
        })?;
        buf.extend_from_slice(head);
        buf.resize(len, 0);
        Ok(Assembly {
            buf,
            head: head.len(),
        })
    }

    /// The room after `head`, to read into.
    pub fn rest(&mut self) -> &mut [u8] {
        self.buf.get_mut(self.head..).unwrap_or_default()
    }

    /// The result, given that `got` bytes of the rest were filled.
    pub fn finish(mut self, got: usize) -> Bytes {
        self.buf.truncate(self.head.saturating_add(got));
        Bytes::from(self.buf)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    /// Serves `data`, at most `cap` bytes per request; `ends_at` simulates
    /// an object that shrank.
    struct Src {
        data: Vec<u8>,
        cap: usize,
        ends_at: usize,
        calls: AtomicUsize,
    }

    impl RangeSource for Src {
        fn size(&self) -> u64 {
            self.data.len() as u64
        }
        fn path(&self) -> &str {
            "b/k"
        }
        fn noun(&self) -> &'static str {
            "object"
        }
        async fn get_range_into(&self, range: ByteRange, dst: &mut [u8]) -> Result<usize> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            let ByteRange::Bounded { start, end } = range else {
                panic!("always bounded: {range:?}");
            };
            assert_eq!((end - start) as usize, dst.len());
            let start = start as usize;
            let n = dst
                .len()
                .min(self.cap)
                .min(self.ends_at.saturating_sub(start));
            dst[..n].copy_from_slice(&self.data[start..start + n]);
            Ok(n)
        }
    }

    fn src(len: usize, cap: usize) -> Src {
        Src {
            data: (0..len).map(|i| (i * 31) as u8).collect(),
            cap,
            ends_at: len,
            calls: AtomicUsize::new(0),
        }
    }

    // spec: none
    // The read contract of fsfast-core (`ReadHandle::read_at_into`): clamped
    // to the size, short answers are asked for again.
    #[tokio::test]
    async fn short_answers_are_asked_for_again() {
        let s = src(1000, 300);
        let mut dst = vec![0xEE; 1200];
        assert_eq!(read_at_into_retrying(&s, 100, &mut dst).await.unwrap(), 900);
        assert_eq!(&dst[..900], &s.data[100..]);
        assert!(dst[900..].iter().all(|b| *b == 0xEE));
        assert_eq!(s.calls.load(Ordering::Relaxed), 3);
        // At and past the end: no request.
        assert_eq!(read_at_into_retrying(&s, 1000, &mut dst).await.unwrap(), 0);
        assert_eq!(read_at_into_retrying(&s, 5000, &mut dst).await.unwrap(), 0);
        assert_eq!(read_at_into_retrying(&s, 0, &mut []).await.unwrap(), 0);
        assert_eq!(s.calls.load(Ordering::Relaxed), 3);
    }

    // spec: none
    // fsfast's own rule: a pinned object that ends early, or a server that
    // never delivers, is an error and not a short result.
    #[tokio::test]
    async fn an_object_that_ended_early_and_endless_short_answers_are_errors() {
        let mut s = src(1000, 300);
        s.ends_at = 400;
        let mut dst = vec![0; 1000];
        let e = read_at_into_retrying(&s, 0, &mut dst).await.unwrap_err();
        assert_eq!(e.kind(), ErrorKind::Protocol);
        assert!(e.to_string().contains("object ended at 400 bytes"), "{e}");

        let s = src(1000, 1);
        let e = read_at_into_retrying(&s, 0, &mut dst).await.unwrap_err();
        assert_eq!(e.kind(), ErrorKind::Protocol);
        assert_eq!(s.calls.load(Ordering::Relaxed), SHORT_READ_ATTEMPTS);
    }

    // spec: none
    // fsfast's own rule for the first request of `read_range`.
    #[test]
    fn the_first_window_is_the_range_or_its_first_part() {
        let b = |start, end| ByteRange::Bounded { start, end };
        assert_eq!(first_window(b(5, 5), 10, true), None);
        assert_eq!(first_window(b(5, 25), 10, true), Some(b(5, 25)));
        assert_eq!(first_window(b(5, 26), 10, true), Some(b(5, 15)));
        assert_eq!(first_window(ByteRange::From(7), 10, true), Some(b(7, 17)));
        assert_eq!(first_window(ByteRange::Full, 10, true), Some(b(0, 10)));
        assert_eq!(
            first_window(ByteRange::Suffix(20), 10, true),
            Some(ByteRange::Suffix(20))
        );
        assert_eq!(first_window(ByteRange::Suffix(21), 10, true), None);
        assert_eq!(first_window(ByteRange::Suffix(0), 10, true), None);
        assert_eq!(first_window(ByteRange::Suffix(20), 10, false), None);
        assert_eq!(
            first_window(ByteRange::From(u64::MAX - 1), 10, true),
            Some(b(u64::MAX - 1, u64::MAX))
        );
    }

    // spec: none
    #[test]
    fn an_assembly_is_head_then_what_was_filled() {
        let mut a = Assembly::new(b"abc", 5, "p").unwrap();
        assert_eq!(a.rest().len(), 5);
        a.rest()[..2].copy_from_slice(b"de");
        assert_eq!(&a.finish(2)[..], b"abcde");
        let e = Assembly::new(b"abc", usize::MAX, "p").unwrap_err();
        assert_eq!(e.kind(), ErrorKind::Io);
    }
}
