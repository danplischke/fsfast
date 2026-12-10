//! Virtual large objects (docs/DST_PLAN.md section 4.4): an object
//! defined by a length and a byte generator, with no stored bytes, so that
//! reads, ranged copies and part numbering cross 2^31, 2^32 and the
//! 10,000-part limit at no memory cost.
//!
//! Byte `i` of object `seed` is a pure function of `(seed, i)`, so any
//! range can be produced or checked on its own; [`VObj::check`] reports the
//! first wrong offset.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use bytes::Bytes;
use fsfast_core::{FileInfo, IoHints, ReadHandle, Result};

use crate::rng::mix64;

/// A generated object: `size` bytes, byte `i` = [`VObj::byte_at`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VObj {
    /// Generator seed.
    pub seed: u64,
    /// Length in bytes (may exceed the address space of a real buffer).
    pub size: u64,
}

/// Interesting sizes: just around the 2^31 and 2^32 boundaries and the
/// 10,000-part limit at small part sizes.
pub const BOUNDARY_SIZES: [u64; 6] = [
    (1 << 31) + 17,
    (1 << 32) - 3,
    (1 << 32) + 4097,
    (1 << 33) + 1,
    10_000 * 4096 + 1,
    5,
];

impl VObj {
    /// Byte `i` of the object.
    #[inline]
    pub fn byte_at(&self, i: u64) -> u8 {
        let w = mix64(self.seed ^ mix64(i >> 3));
        (w >> ((i & 7) * 8)) as u8
    }

    /// Fill `buf` with the bytes starting at `off`.
    pub fn fill(&self, off: u64, buf: &mut [u8]) {
        for (k, b) in buf.iter_mut().enumerate() {
            *b = self.byte_at(off + k as u64);
        }
    }

    /// The bytes `[off, off + len)` clamped to the size.
    pub fn read(&self, off: u64, len: usize) -> Bytes {
        let end = off.saturating_add(len as u64).min(self.size);
        if off >= end {
            return Bytes::new();
        }
        let mut v = vec![0u8; (end - off) as usize];
        self.fill(off, &mut v);
        Bytes::from(v)
    }

    /// `None` if `data` equals the bytes at `off`, else the absolute offset
    /// of the first difference.
    pub fn check(&self, off: u64, data: &[u8]) -> Option<u64> {
        data.iter()
            .enumerate()
            .find(|(k, b)| **b != self.byte_at(off + *k as u64))
            .map(|(k, _)| off + k as u64)
    }
}

/// A [`ReadHandle`] over a [`VObj`], counting the bytes it served (cost
/// oracle).
#[derive(Debug)]
pub struct VirtualHandle {
    obj: VObj,
    info: FileInfo,
    hints: IoHints,
    served: Arc<AtomicU64>,
}

impl VirtualHandle {
    /// A handle on `obj`, reported under `name`, with `hints`.
    pub fn new(name: &str, obj: VObj, hints: IoHints) -> Self {
        VirtualHandle {
            obj,
            info: FileInfo::file(name, obj.size),
            hints,
            served: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Counter of bytes returned by `read_at` (shared, so the world keeps
    /// it after the handle moved into a reader).
    pub fn served(&self) -> Arc<AtomicU64> {
        self.served.clone()
    }
}

#[fsfast_core::async_trait]
impl ReadHandle for VirtualHandle {
    fn info(&self) -> &FileInfo {
        &self.info
    }

    fn io_hints(&self) -> IoHints {
        self.hints
    }

    async fn read_at(&self, offset: u64, len: usize) -> Result<Bytes> {
        let b = self.obj.read(offset, len);
        self.served.fetch_add(b.len() as u64, Ordering::Relaxed);
        Ok(b)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_are_consistent() {
        let o = VObj {
            seed: 7,
            size: (1 << 32) + 10,
        };
        let a = o.read((1 << 32) - 4, 12);
        assert_eq!(a.len(), 12);
        let b = o.read((1 << 32) - 1, 4);
        assert_eq!(&a[3..7], &b[..]);
        assert_eq!(o.check((1 << 32) - 4, &a), None);
        let mut bad = a.to_vec();
        bad[5] ^= 1;
        assert_eq!(o.check((1 << 32) - 4, &bad), Some((1 << 32) + 1));
        assert!(o.read(o.size, 4).is_empty());
        assert_eq!(o.read(o.size - 2, 4).len(), 2);
    }
}
