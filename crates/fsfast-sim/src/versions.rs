//! The version log: ground truth of every content a path held, with the
//! logical instant it appeared (docs/DST_PLAN.md section 4.5, families 2
//! and 3, for a backend without a request log of its own).
//!
//! The simulator sees the storage substrate directly. After every
//! primitive that may change it (each mutating `FileSystem` call and each
//! write-handle call of [`crate::simfs::SimFs`], and every second-actor
//! mutation), the world's observer takes a snapshot of every file, and the
//! log records each path whose content changed at a new logical instant.
//! Because the substrate (`fsfast-memory`) applies each call synchronously
//! and the world is single-threaded, no state can appear and disappear
//! between two observations.
//!
//! Oracles then ask: was `data` the content (or a slice of the content) of
//! `path` at some instant during `[from, to]`? Reads that return bytes
//! that no version ever held, a shifted or truncated copy, a mix of two
//! versions, are caught that way without a full model.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use bytes::Bytes;

/// Takes a snapshot of every file: canonical path to content. `None` when
/// the substrate cannot be observed right now (the call is skipped).
pub type Observer = dyn Fn() -> Option<BTreeMap<String, Bytes>> + Send + Sync;

#[derive(Default)]
struct Inner {
    clock: u64,
    /// Per path: `(instant, content)` in instant order; `None` = absent.
    log: BTreeMap<String, Vec<(u64, Option<Bytes>)>>,
    last: BTreeMap<String, Bytes>,
    observations: u64,
}

/// The version log of one world.
pub struct Versions {
    observer: Arc<Observer>,
    inner: Mutex<Inner>,
}

impl std::fmt::Debug for Versions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Versions").finish_non_exhaustive()
    }
}

impl Versions {
    /// A log fed by `observer`; takes the initial snapshot.
    pub fn new(observer: Arc<Observer>) -> Arc<Self> {
        let v = Arc::new(Versions {
            observer,
            inner: Mutex::new(Inner::default()),
        });
        v.observe();
        v
    }

    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The current logical instant (advances on every change and every
    /// [`Versions::now`] call, so operation boundaries are ordered with
    /// respect to changes).
    pub fn now(&self) -> u64 {
        let mut g = self.inner();
        g.clock += 1;
        g.clock
    }

    /// Observe the substrate and log every change at a new instant.
    pub fn observe(&self) {
        let Some(snap) = (self.observer)() else {
            return;
        };
        let mut g = self.inner();
        g.observations += 1;
        let mut changed: Vec<(String, Option<Bytes>)> = Vec::new();
        for (p, d) in &snap {
            if g.last.get(p) != Some(d) {
                changed.push((p.clone(), Some(d.clone())));
            }
        }
        for p in g.last.keys() {
            if !snap.contains_key(p) {
                changed.push((p.clone(), None));
            }
        }
        if changed.is_empty() {
            return;
        }
        g.clock += 1;
        let t = g.clock;
        for (p, d) in changed {
            g.log.entry(p).or_default().push((t, d));
        }
        g.last = snap;
    }

    /// The current content of `path` (after a fresh observation).
    pub fn current(&self, path: &str) -> Option<Bytes> {
        self.observe();
        self.inner().last.get(path).cloned()
    }

    /// Every content `path` held at some instant in `[from, to]`
    /// (`None` = the path did not exist).
    pub fn during(&self, path: &str, from: u64, to: u64) -> Vec<Option<Bytes>> {
        let g = self.inner();
        let Some(log) = g.log.get(path) else {
            return vec![None];
        };
        let mut out = Vec::new();
        // The version alive at `from`.
        let alive = log.iter().rev().find(|(t, _)| *t <= from);
        match alive {
            Some((_, d)) => out.push(d.clone()),
            None => out.push(None),
        }
        for (t, d) in log {
            if *t > from && *t <= to {
                out.push(d.clone());
            }
        }
        out
    }

    /// Whether `data` equals `[start, end)` of some version of `path`
    /// during `[from, to]`, with the range resolved against that
    /// version's length by `resolve`.
    pub fn matches_slice(
        &self,
        path: &str,
        from: u64,
        to: u64,
        data: &[u8],
        resolve: impl Fn(u64) -> (u64, u64),
    ) -> bool {
        self.during(path, from, to).iter().flatten().any(|v| {
            let (s, e) = resolve(v.len() as u64);
            v.get(s as usize..e as usize) == Some(data)
        })
    }

    /// Whether `data` equals some full version of `path` during
    /// `[from, to]`.
    pub fn matches_full(&self, path: &str, from: u64, to: u64, data: &[u8]) -> bool {
        self.during(path, from, to)
            .iter()
            .flatten()
            .any(|v| &v[..] == data)
    }

    /// Whether `data` is a *torn* read of `path` during `[from, to]`: its
    /// length is the resolved range length of some version, and every byte
    /// at offset `start + i` is that byte of some (possibly different)
    /// version. What an unpinned backend (a local file, SMB, SFTP) returns
    /// when a reader overlaps a writer: chunks of different versions.
    pub fn matches_torn(
        &self,
        path: &str,
        from: u64,
        to: u64,
        data: &[u8],
        resolve: impl Fn(u64) -> (u64, u64),
    ) -> bool {
        let vs: Vec<Bytes> = self.during(path, from, to).into_iter().flatten().collect();
        vs.iter().any(|v| {
            let (s, e) = resolve(v.len() as u64);
            e - s == data.len() as u64
                && data.iter().enumerate().all(|(i, b)| {
                    let at = s as usize + i;
                    vs.iter().any(|u| u.get(at) == Some(b))
                })
        })
    }

    /// Number of observations taken (for the report).
    pub fn observations(&self) -> u64 {
        self.inner().observations
    }

    /// Every path that ever held a file.
    pub fn paths(&self) -> Vec<String> {
        self.inner().log.keys().cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logs_changes_with_instants() {
        let state = Arc::new(Mutex::new(BTreeMap::<String, Bytes>::new()));
        let s2 = state.clone();
        let v = Versions::new(Arc::new(move || Some(s2.lock().unwrap().clone())));
        let t0 = v.now();
        state
            .lock()
            .unwrap()
            .insert("/a".into(), Bytes::from_static(b"one"));
        v.observe();
        let t1 = v.now();
        state
            .lock()
            .unwrap()
            .insert("/a".into(), Bytes::from_static(b"two"));
        v.observe();
        state.lock().unwrap().remove("/a");
        v.observe();
        let t2 = v.now();
        assert!(v.matches_full("/a", t0, t1, b"one"));
        assert!(!v.matches_full("/a", t0, t1, b"two"));
        assert!(v.matches_full("/a", t1, t2, b"two"));
        assert_eq!(v.during("/a", t2, t2), vec![None]);
        assert!(v.matches_slice("/a", t1, t2, b"wo", |n| (1, n)));
    }
}
