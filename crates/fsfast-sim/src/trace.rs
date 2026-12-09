//! The trace recorder and the trace hash (docs/DST_PLAN.md section 4.7).
//!
//! Every run folds into a running hash each client operation and its
//! result, each simulated wire event, each local-disk operation, each task
//! poll (by per-world task ordinal, never by tokio's process-global task id)
//! and, at the end, the number of draws per random stream. Two runs of the
//! same seed must produce the same hash; when they do not, the per-event
//! digests locate the first divergent event, and a re-run with text kept
//! prints it.
//!
//! The recorder is shared by the hooks of one world (which must be
//! `Send + Sync`), hence the mutex; a world runs on one thread, so the lock
//! is never contended.

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};

use crate::rng::{FNV_OFFSET, fnv1a, mix64};

/// Event categories (the first input of every event's digest).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Tag {
    /// World start (seed, configuration).
    Start = 1,
    /// A task spawned through the spawn seam (ordinal, source location).
    Spawn,
    /// A gated poll (task ordinal, poll index).
    Poll,
    /// A poll skipped by the perturbation adapter.
    Delay,
    /// A client operation invoked.
    OpStart,
    /// A client operation's result.
    OpEnd,
    /// A client operation dropped at a poll index.
    Cancel,
    /// A blocking job handed to the simulator.
    Blocking,
    /// A local-disk operation.
    Disk,
    /// A simulated network event.
    Net,
    /// An injected fault.
    Fault,
    /// A runtime task observed through tokio's unstable hooks.
    RtTask,
    /// Quiescence reached (virtual time).
    Quiesce,
    /// End of run (per-stream draw counts and other totals).
    End,
    /// Free-form world-specific event.
    Note,
}

#[derive(Debug, Default)]
struct Inner {
    hash: u64,
    digests: Vec<u64>,
    text: Option<Vec<String>>,
    echo: bool,
}

/// A world's trace: running hash, per-event digests, optional text.
#[derive(Debug, Clone)]
pub struct Trace {
    inner: Arc<Mutex<Inner>>,
}

impl Trace {
    /// A recorder; `keep_text` keeps a printable line per event, `echo`
    /// also prints each line to stderr as it happens (`dst replay --trace`).
    pub fn new(keep_text: bool, echo: bool) -> Self {
        Trace {
            inner: Arc::new(Mutex::new(Inner {
                hash: FNV_OFFSET,
                digests: Vec::new(),
                text: keep_text.then(Vec::new),
                echo,
            })),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Record an event made of numbers. `text` is only evaluated when text
    /// is kept.
    pub fn record(&self, tag: Tag, nums: &[u64], text: impl FnOnce() -> String) {
        let mut d = mix64(tag as u64);
        for n in nums {
            d = mix64(d ^ *n);
        }
        self.push(tag, d, text);
    }

    /// Record an event whose content is a string (hashed byte for byte).
    pub fn record_str(&self, tag: Tag, s: &str) {
        let d = fnv1a(mix64(tag as u64), s.as_bytes());
        self.push(tag, d, || s.to_owned());
    }

    /// Record an event whose content is anything `Display`: formatted once,
    /// hashed, and kept as text when text is kept.
    pub fn record_fmt(&self, tag: Tag, args: fmt::Arguments<'_>) {
        let s = fmt::format(args);
        self.record_str(tag, &s);
    }

    fn push(&self, tag: Tag, digest: u64, text: impl FnOnce() -> String) {
        let mut g = self.lock();
        g.hash = mix64(g.hash ^ digest);
        let h = g.hash;
        g.digests.push(h);
        if g.text.is_some() || g.echo {
            let line = format!("{:>6} {:?} {}", g.digests.len() - 1, tag, text());
            if g.echo {
                eprintln!("{line}");
            }
            if let Some(t) = g.text.as_mut() {
                t.push(line);
            }
        }
    }

    /// The running hash.
    pub fn hash(&self) -> u64 {
        self.lock().hash
    }

    /// Number of events recorded.
    pub fn len(&self) -> usize {
        self.lock().digests.len()
    }

    /// Whether no event was recorded.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The running hash after each event.
    pub fn digests(&self) -> Vec<u64> {
        self.lock().digests.clone()
    }

    /// The kept text lines (empty unless text was kept).
    pub fn text(&self) -> Vec<String> {
        self.lock().text.clone().unwrap_or_default()
    }
}

/// Index of the first event at which two digest sequences differ (`None`
/// when identical; the shorter length when one is a prefix of the other).
pub fn first_divergence(a: &[u64], b: &[u64]) -> Option<usize> {
    match a.iter().zip(b).position(|(x, y)| x != y) {
        Some(i) => Some(i),
        None if a.len() == b.len() => None,
        None => Some(a.len().min(b.len())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_depends_on_order_and_content() {
        let a = Trace::new(true, false);
        a.record(Tag::Poll, &[1, 2], || "p".into());
        a.record_str(Tag::Note, "x");
        let b = Trace::new(false, false);
        b.record(Tag::Poll, &[1, 2], || unreachable!("text not kept"));
        b.record_str(Tag::Note, "x");
        assert_eq!(a.hash(), b.hash());
        let c = Trace::new(false, false);
        c.record_str(Tag::Note, "x");
        c.record(Tag::Poll, &[1, 2], String::new);
        assert_ne!(a.hash(), c.hash());
        assert_eq!(first_divergence(&a.digests(), &c.digests()), Some(0));
        assert_eq!(first_divergence(&a.digests(), &b.digests()), None);
        assert_eq!(a.text().len(), 2);
    }
}
