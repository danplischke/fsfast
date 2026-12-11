//! Coverage feedback (docs/DST_PLAN.md section 4.8): `sometimes!`
//! counters and await-point probes for the cancellation report of
//! section 4.1.
//!
//! * [`sometimes`] counts how often a named state or fault class was
//!   reached in a run ([`crate::world::Stats::sometimes`]). A world
//!   [`declare`]s the counters it expects, so a counter that stays at zero
//!   over a whole swarm shows up in the `dst` report instead of being
//!   silently absent.
//! * [`Cover`] attributes cancellations to await points. Every simulated
//!   primitive a client operation can await (a `FileSystem` call on
//!   [`crate::simfs::SimFs`], a handle call, a local-disk call) opens a
//!   [`Probe`] labelled with the primitive's name. When the driver drops an
//!   operation (cancellation by poll count), the probes still pending at
//!   that instant name the await points it was cancelled at; when none is
//!   pending the operation was cancelled between primitives or before its
//!   first poll, which is recorded as `between:<last label>` or `start`.
//!   The per-kind sets end up in [`crate::world::Stats::cancel_points`] and
//!   `dst run` prints, per core default method, which of its await points
//!   were hit ([`DEFAULT_AWAIT_POINTS`]).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use crate::sched::{cancelling, current_op};
use crate::world::Sim;

/// Count one occurrence of `name` in this run.
pub fn sometimes(sim: &Sim, name: &str) {
    *sim.stats_mut()
        .sometimes
        .entry(name.to_owned())
        .or_default() += 1;
}

/// `sometimes!(sim, "name")`: count one occurrence of a named state.
#[macro_export]
macro_rules! sometimes {
    ($sim:expr, $name:expr) => {
        $crate::cover::sometimes(&$sim, $name)
    };
}

/// Make `names` appear in the report (at zero when never hit).
pub fn declare(sim: &Sim, names: &[&str]) {
    let mut st = sim.stats_mut();
    for n in names {
        st.sometimes.entry((*n).to_owned()).or_default();
    }
}

/// The fault classes of docs/DST_PLAN.md section 7 that the Phase 1
/// worlds inject, as `sometimes` counter names (`fault:<class>`).
pub const FAULT_CLASSES: &[&str] = &[
    "fault:timing",
    "fault:error-before-effect",
    "fault:error-after-effect",
    "fault:hang",
    "fault:partial-effect",
    "fault:stream",
    "fault:contract-violation",
    "fault:capacity",
    "fault:concurrent-mutation",
    "fault:cancellation",
    "fault:shutdown-panic",
];

/// The await points of the core default method bodies
/// (`crates/fsfast-core/src/fs.rs`), named by the probe labels of the
/// primitives they await, in source order. `start` is the instant before
/// the first poll. The cancellation report checks every one was hit.
pub const DEFAULT_AWAIT_POINTS: &[(&str, &[&str])] = &[
    ("exists", &["start", "info"]),
    ("cat_file", &["start", "open_read", "read_at", "read.close"]),
    (
        "cat_ranges",
        &["start", "open_read", "read_at", "read.close"],
    ),
    (
        "pipe_file",
        &["start", "open_write", "write", "close", "abort"],
    ),
    ("rm_files", &["start", "rm_file"]),
    ("makedirs", &["start", "info", "mkdir"]),
    (
        "cp_file",
        &[
            "start",
            "open_read",
            "open_write",
            "read_at",
            // Only on a short chunk of an unpinned handle (F-p1-003).
            "current_size",
            "write",
            "close",
            "read.close",
            "abort",
        ],
    ),
    (
        "mv_file",
        &[
            "start",
            "open_read",
            "open_write",
            "read_at",
            // Only on a short chunk of an unpinned handle (F-p1-003).
            "current_size",
            "write",
            "close",
            "read.close",
            "abort",
            "rm_file",
        ],
    ),
    (
        "put_file",
        &[
            "start",
            "local:open",
            "open_write",
            "local:read",
            "write",
            "close",
            "abort",
        ],
    ),
    (
        "get_file",
        &[
            "start",
            "open_read",
            "local:open",
            "read_at",
            // Only on a short chunk of an unpinned handle (F-p1-003).
            "current_size",
            "local:write",
            "local:flush",
            "read.close",
            "local:remove",
        ],
    ),
    (
        // pipe_file with empty data never calls write.
        "touch",
        &["start", "info", "open_write", "close", "abort"],
    ),
    ("find", &["start", "info", "ls"]),
];

#[derive(Debug, Default)]
struct OpState {
    kind: String,
    /// Labels of probes currently pending (a multiset).
    pending: Vec<&'static str>,
    /// The last label entered.
    last: Option<&'static str>,
    /// Labels recorded for this operation's cancellation.
    hits: Vec<String>,
}

/// Await-point attribution for one world (see the module docs).
#[derive(Debug)]
pub struct Cover {
    sim: Sim,
    ops: Mutex<BTreeMap<u64, OpState>>,
}

impl Cover {
    /// A probe registry for `sim`.
    pub fn new(sim: Sim) -> Arc<Self> {
        Arc::new(Cover {
            sim,
            ops: Mutex::new(BTreeMap::new()),
        })
    }

    fn ops(&self) -> MutexGuard<'_, BTreeMap<u64, OpState>> {
        self.ops.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Operation `id` of kind `kind` starts.
    pub fn begin(&self, id: u64, kind: &str) {
        self.ops().insert(
            id,
            OpState {
                kind: kind.to_owned(),
                ..OpState::default()
            },
        );
    }

    /// Operation `id` ended; `cancelled` when the driver dropped it after
    /// `inner_polls` polls of the operation itself.
    pub fn end(&self, id: u64, cancelled: bool, inner_polls: u64) {
        let Some(mut st) = self.ops().remove(&id) else {
            return;
        };
        if !cancelled {
            return;
        }
        if st.hits.is_empty() {
            if inner_polls == 0 {
                st.hits.push("start".to_owned());
            } else if !st.pending.is_empty() {
                st.hits.extend(st.pending.iter().map(|l| (*l).to_owned()));
            } else {
                st.hits
                    .push(format!("between:{}", st.last.unwrap_or("start")));
            }
        }
        let mut stats = self.sim.stats_mut();
        let set = stats.cancel_points.entry(st.kind.clone()).or_default();
        set.extend(st.hits);
    }

    /// Open a probe for the primitive `label`, attributed to the operation
    /// being polled (none outside an operation: the probe is inert).
    pub fn probe(self: &Arc<Self>, label: &'static str) -> Probe {
        let op = current_op().map(|o| o.id);
        if let Some(id) = op
            && let Some(st) = self.ops().get_mut(&id)
        {
            st.pending.push(label);
            st.last = Some(label);
        }
        Probe {
            cover: self.clone(),
            op,
            label,
            done: false,
        }
    }

    fn leave(&self, id: u64, label: &'static str, completed: bool) {
        let mut ops = self.ops();
        let Some(st) = ops.get_mut(&id) else {
            return;
        };
        if let Some(i) = st.pending.iter().position(|l| *l == label) {
            st.pending.swap_remove(i);
        }
        if !completed && cancelling() {
            st.hits.push(label.to_owned());
        }
    }

    /// Mark `label` pending for the current operation while a poll-based
    /// primitive (a local file read or write) is not ready.
    pub fn set_pending(&self, label: &'static str, pending: bool) {
        let Some(id) = current_op().map(|o| o.id) else {
            return;
        };
        let mut ops = self.ops();
        let Some(st) = ops.get_mut(&id) else {
            return;
        };
        let at = st.pending.iter().position(|l| *l == label);
        match (pending, at) {
            (true, None) => {
                st.pending.push(label);
                st.last = Some(label);
            }
            (false, Some(i)) => {
                st.pending.swap_remove(i);
            }
            (true, Some(_)) => {}
            (false, None) => st.last = Some(label),
        }
    }
}

/// An open await-point probe; [`Probe::done`] when the primitive finished.
/// Dropped without `done` while the driver cancels the operation, it
/// records its label as a cancellation point.
#[derive(Debug)]
pub struct Probe {
    cover: Arc<Cover>,
    op: Option<u64>,
    label: &'static str,
    done: bool,
}

impl Probe {
    /// The primitive completed.
    pub fn done(mut self) {
        self.done = true;
        if let Some(id) = self.op {
            self.cover.leave(id, self.label, true);
        }
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        if !self.done
            && let Some(id) = self.op
        {
            self.cover.leave(id, self.label, false);
        }
    }
}

/// Per default method: `(await points hit, await points expected)` from
/// the aggregated cancellation sets of a swarm. `between:<x>` counts as
/// the await point that follows `x` in the method body only when the
/// primitive after `x` has no probe of its own; it is reported separately.
pub fn default_coverage(
    points: &BTreeMap<String, std::collections::BTreeSet<String>>,
) -> Vec<(&'static str, Vec<&'static str>, Vec<&'static str>)> {
    DEFAULT_AWAIT_POINTS
        .iter()
        .map(|(kind, expected)| {
            let got = points.get(*kind);
            let (hit, missed): (Vec<&str>, Vec<&str>) = expected
                .iter()
                .partition(|p| got.is_some_and(|g| g.contains(**p)));
            (*kind, hit, missed)
        })
        .collect()
}
