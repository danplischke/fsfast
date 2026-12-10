//! The history recorder and a linearizability checker
//! (docs/DST_PLAN.md section 4.5, family 2: "the client-side history
//! (invocation time, return time, arguments, result) is recorded and
//! checked for linearizability").
//!
//! Each client operation is recorded with a logical invocation and return
//! step. The checker (Wing and Gong's search with Lowe's memoisation)
//! looks for one total order of the operations, consistent with real time
//! (an operation that returned before another was invoked comes first),
//! in which applying each operation to [`ModelFs`] gives the result the
//! system returned. Operations whose outcome is unknown (cancelled ones)
//! may take effect at any point after their invocation, or not at all.
//! Faults injected by the simulator are ground truth: an error injected
//! before the effect means the operation did not happen; one injected after
//! the effect means it happened and its response was lost.

use std::collections::HashSet;
use std::hash::Hasher;

use fsfast_core::ErrorKind;

use crate::model::{Call, ModelFs, Outcome};
use crate::rng::{FNV_OFFSET, fnv1a};

/// What the system reported for an operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Observed {
    /// It returned this outcome.
    Done(Outcome),
    /// It was cancelled (dropped) before returning: it may or may not have
    /// taken effect.
    Cancelled,
}

/// A fault the simulator injected into an operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Injected {
    /// The error was returned before the backend was called.
    Before(ErrorKind),
    /// The backend call succeeded; the error replaced its response.
    After(ErrorKind),
}

/// One recorded operation.
#[derive(Debug, Clone)]
pub struct HistOp {
    /// Operation id (world-unique).
    pub id: u64,
    /// Client index.
    pub client: usize,
    /// What was called.
    pub call: Call,
    /// Logical step of the invocation.
    pub invoke: u64,
    /// Logical step of the return or cancellation (`None`: still running
    /// when the history was taken).
    pub ret: Option<u64>,
    /// The result.
    pub observed: Observed,
    /// An injected fault, if any.
    pub injected: Option<Injected>,
}

/// The history of one world.
#[derive(Debug, Default, Clone)]
pub struct History {
    ops: Vec<HistOp>,
    step: u64,
}

impl History {
    /// An empty history.
    pub fn new() -> Self {
        Self::default()
    }

    /// Record an invocation; returns its step.
    pub fn invoke(&mut self, id: u64, client: usize, call: Call) -> u64 {
        self.step += 1;
        self.ops.push(HistOp {
            id,
            client,
            call,
            invoke: self.step,
            ret: None,
            observed: Observed::Cancelled,
            injected: None,
        });
        self.step
    }

    /// Record the return (or cancellation) of operation `id`.
    pub fn complete(&mut self, id: u64, observed: Observed) {
        self.step += 1;
        let step = self.step;
        if let Some(op) = self.ops.iter_mut().rev().find(|o| o.id == id) {
            op.ret = Some(step);
            op.observed = observed;
        }
    }

    /// Attach an injected fault to operation `id`.
    pub fn inject(&mut self, id: u64, inj: Injected) {
        if let Some(op) = self.ops.iter_mut().rev().find(|o| o.id == id) {
            op.injected.get_or_insert(inj);
        }
    }

    /// The recorded operations.
    pub fn ops(&self) -> &[HistOp] {
        &self.ops
    }
}

/// Why a history is not linearizable.
#[derive(Debug, Clone)]
pub struct Violation {
    /// Human-readable explanation (deepest consistent prefix, then the
    /// candidates that could not be placed next with the model's answer).
    pub report: String,
}

/// How an operation is treated by the search.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    /// Returned: must be linearized, result must match.
    Required,
    /// Cancelled: may be linearized (any result) or left out.
    Optional,
}

struct Search<'a> {
    ops: Vec<&'a HistOp>,
    roles: Vec<Role>,
    seen: HashSet<(Vec<u64>, u64)>,
    best: (usize, Vec<usize>),
    budget: u64,
    /// Partial-order reductions on (`DST_CHECK_NO_REDUCE` turns them off).
    reduce: bool,
}

fn model_hash(m: &ModelFs) -> u64 {
    struct Fnv(u64);
    impl Hasher for Fnv {
        fn finish(&self) -> u64 {
            self.0
        }
        fn write(&mut self, bytes: &[u8]) {
            self.0 = fnv1a(self.0, bytes);
        }
    }
    let mut h = Fnv(FNV_OFFSET);
    m.state_hash(&mut h);
    h.finish()
}

/// Apply an operation as it really happened: `None` when it cannot be
/// placed here (its result disagrees with the model).
fn step(model: &mut ModelFs, op: &HistOp, role: Role) -> Option<()> {
    match (op.injected, &op.observed) {
        (Some(Injected::After(k)), obs) => {
            if role == Role::Required && *obs != Observed::Done(Outcome::Err(k)) {
                return None;
            }
            // The backend call succeeded, then the response was replaced.
            let out = model.apply(&op.call);
            if out.is_err() {
                return None;
            }
            if let Call::OpenWrite { h, .. } = &op.call {
                // The wrapper drops the handle it did not return.
                model.apply(&Call::Drop { h: *h });
            }
            Some(())
        }
        (_, Observed::Cancelled) => {
            let out = model.apply(&op.call);
            if out == Outcome::NoHandle {
                return None;
            }
            if let (Call::OpenWrite { h, .. }, false) = (&op.call, out.is_err()) {
                // Opened, but the handle was dropped with the future.
                model.apply(&Call::Drop { h: *h });
            }
            Some(())
        }
        (_, Observed::Done(obs)) => (model.apply(&op.call) == *obs).then_some(()),
    }
}

impl Search<'_> {
    fn run(&mut self, model: &ModelFs, done: &mut Vec<u64>, order: &mut Vec<usize>) -> bool {
        let n = self.ops.len();
        let is_done = |done: &Vec<u64>, i: usize| done[i / 64] >> (i % 64) & 1 == 1;
        let all_required = (0..n).all(|i| self.roles[i] == Role::Optional || is_done(done, i));
        if all_required {
            return true;
        }
        if self.budget == 0 {
            return false;
        }
        self.budget -= 1;
        let max_placed = order.iter().map(|&i| self.ops[i].invoke).max().unwrap_or(0);
        let here = model_hash(model);
        // Memo key: the placed set without the cancelled operations that
        // can no longer be placed (dropped before something already placed
        // was invoked). Whether such an op was placed or left out only
        // shows in the model state, which is part of the key, and it
        // cannot change `max_placed` (its own invocation precedes that).
        // Without this, every cancelled op doubles the states for the
        // rest of the search.
        let mut key = done.clone();
        if self.reduce {
            for i in 0..n {
                if self.roles[i] == Role::Optional
                    && self.ops[i].ret.is_some_and(|r| max_placed > r)
                {
                    key[i / 64] &= !(1 << (i % 64));
                }
            }
        }
        if !self.seen.insert((key, here)) {
            return false;
        }
        if order.len() > self.best.0 || self.best.1.is_empty() {
            self.best = (order.len(), order.clone());
        }
        // The earliest return among required operations not yet placed:
        // nothing invoked after it may be placed before it.
        let horizon = (0..n)
            .filter(|&i| !is_done(done, i) && self.roles[i] == Role::Required)
            .filter_map(|i| self.ops[i].ret)
            .min()
            .unwrap_or(u64::MAX);
        // (`max_placed` above: a cancelled operation that takes effect does
        // so before it was dropped, so it cannot follow anything invoked
        // after that.)
        // Partial-order reduction 1: a required read-only operation (one
        // that never changes the model, wherever it is placed) whose
        // result matches the model now dominates every later placement of
        // it, as long as placing it now does not tighten the real-time constraint on cancelled
        // operations (no pending optional op returned before it was
        // invoked). Place it and do not branch.
        let earliest_optional_ret = (0..n)
            .filter(|&i| !is_done(done, i) && self.roles[i] == Role::Optional)
            .filter_map(|i| self.ops[i].ret)
            .filter(|&r| r >= max_placed)
            .min()
            .unwrap_or(u64::MAX);
        for i in 0..n {
            if !self.reduce
                || is_done(done, i)
                || self.roles[i] != Role::Required
                || !self.ops[i].call.is_read_only()
                || self.ops[i].invoke > horizon
                || (self.ops[i].invoke > max_placed && self.ops[i].invoke > earliest_optional_ret)
            {
                continue;
            }
            let mut m = model.clone();
            if step(&mut m, self.ops[i], self.roles[i]).is_none() || model_hash(&m) != here {
                continue;
            }
            done[i / 64] |= 1 << (i % 64);
            order.push(i);
            let ok = self.run(&m, done, order);
            if !ok {
                order.pop();
                done[i / 64] &= !(1 << (i % 64));
            }
            return ok;
        }
        for i in 0..n {
            if is_done(done, i) || self.ops[i].invoke > horizon {
                continue;
            }
            if self.roles[i] == Role::Optional && self.ops[i].ret.is_some_and(|r| max_placed > r) {
                continue;
            }
            let mut m = model.clone();
            if step(&mut m, self.ops[i], self.roles[i]).is_none() {
                continue;
            }
            // Reduction 2: a cancelled operation that would leave the
            // model unchanged is equivalent to leaving it out, which is
            // never more constrained.
            if self.reduce && self.roles[i] == Role::Optional && model_hash(&m) == here {
                continue;
            }
            done[i / 64] |= 1 << (i % 64);
            order.push(i);
            if self.run(&m, done, order) {
                return true;
            }
            order.pop();
            done[i / 64] &= !(1 << (i % 64));
        }
        false
    }
}

/// Search steps before giving up (`DST_CHECK_BUDGET` overrides the
/// default of 2 million).
fn search_budget() -> u64 {
    std::env::var("DST_CHECK_BUDGET")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2_000_000)
}

/// Check `history` against `initial`. Operations injected with an error
/// before their effect are checked for the injected error and otherwise
/// ignored.
pub fn check(history: &History, initial: &ModelFs) -> Result<(), Violation> {
    let mut pre = Vec::new();
    let mut ops = Vec::new();
    for op in history.ops() {
        match (op.injected, &op.observed) {
            (Some(Injected::Before(k)), Observed::Done(o)) => {
                // A batch call (rm_files) reports the injected error per
                // path.
                let matches = match o {
                    Outcome::Multi(v) => v.iter().all(|r| *r == Err(k)),
                    o => *o == Outcome::Err(k),
                };
                if !matches {
                    pre.push(format!(
                        "op {} {:?}: fault {k:?} injected before the effect, but it returned {o:?}",
                        op.id, op.call
                    ));
                }
            }
            (Some(Injected::Before(_)), Observed::Cancelled) => {}
            _ => ops.push(op),
        }
    }
    if !pre.is_empty() {
        return Err(Violation {
            report: pre.join("\n"),
        });
    }
    let roles: Vec<Role> = ops
        .iter()
        .map(|o| match o.observed {
            Observed::Done(_) => Role::Required,
            Observed::Cancelled => Role::Optional,
        })
        .collect();
    let n = ops.len();
    let mut s = Search {
        ops,
        roles,
        seen: HashSet::new(),
        best: (0, Vec::new()),
        budget: search_budget(),
        reduce: std::env::var_os("DST_CHECK_NO_REDUCE").is_none(),
    };
    let mut done = vec![0u64; n.div_ceil(64).max(1)];
    let mut order = Vec::new();
    if s.run(initial, &mut done, &mut order) {
        return Ok(());
    }
    // Explain: replay the deepest prefix found, then show what each
    // remaining candidate would have returned.
    let mut model = initial.clone();
    let mut report = String::new();
    if s.budget == 0 {
        report.push_str("search budget exhausted (treat as a failure to linearize)\n");
    }
    report.push_str(&format!(
        "no linearization; deepest consistent prefix has {} of {} operations:\n",
        s.best.0, n
    ));
    let mut placed = vec![false; n];
    for &i in &s.best.1 {
        let op = s.ops[i];
        let _ = step(&mut model, op, s.roles[i]);
        placed[i] = true;
        report.push_str(&format!(
            "  ok   op {} c{} {:?}\n",
            op.id, op.client, op.call
        ));
    }
    let horizon = (0..n)
        .filter(|&i| !placed[i] && s.roles[i] == Role::Required)
        .filter_map(|i| s.ops[i].ret)
        .min()
        .unwrap_or(u64::MAX);
    for i in 0..n {
        if placed[i] || s.ops[i].invoke > horizon {
            continue;
        }
        let op = s.ops[i];
        let expected = model.clone().apply(&op.call);
        report.push_str(&format!(
            "  next op {} c{} {:?}\n       returned {:?}{}\n       model    {:?}\n",
            op.id,
            op.client,
            op.call,
            op.observed,
            op.injected
                .map(|i| format!(" (injected {i:?})"))
                .unwrap_or_default(),
            expected
        ));
    }
    Err(Violation { report })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Entry, Mode, Profile, RangeSpec};

    fn pipe(p: &str, d: &[u8]) -> Call {
        Call::Pipe {
            path: p.into(),
            data: d.to_vec(),
            mode: Mode::Overwrite,
        }
    }

    fn cat(p: &str) -> Call {
        Call::Cat {
            path: p.into(),
            range: RangeSpec::Full,
        }
    }

    #[test]
    fn concurrent_writes_may_take_either_order() {
        let mut h = History::new();
        h.invoke(1, 0, pipe("/a", b"1"));
        h.invoke(2, 1, pipe("/a", b"2"));
        h.complete(2, Observed::Done(Outcome::Unit));
        h.complete(1, Observed::Done(Outcome::Unit));
        h.invoke(3, 0, cat("/a"));
        h.complete(3, Observed::Done(Outcome::Data(b"1".to_vec())));
        let m = ModelFs::new(Profile::MEMORY);
        check(&h, &m).unwrap();
        // But a sequential history must respect real time.
        let mut h = History::new();
        h.invoke(1, 0, pipe("/a", b"1"));
        h.complete(1, Observed::Done(Outcome::Unit));
        h.invoke(2, 0, pipe("/a", b"2"));
        h.complete(2, Observed::Done(Outcome::Unit));
        h.invoke(3, 0, cat("/a"));
        h.complete(3, Observed::Done(Outcome::Data(b"1".to_vec())));
        let e = check(&h, &m).unwrap_err();
        assert!(e.report.contains("model"), "{}", e.report);
    }

    #[test]
    fn cancelled_ops_may_or_may_not_apply_and_faults_are_ground_truth() {
        let m = ModelFs::new(Profile::MEMORY);
        for seen in [b"x".to_vec(), Vec::new()] {
            let mut h = History::new();
            h.invoke(1, 0, pipe("/a", b""));
            h.complete(1, Observed::Done(Outcome::Unit));
            h.invoke(2, 0, pipe("/a", b"x"));
            h.complete(2, Observed::Cancelled);
            h.invoke(3, 0, cat("/a"));
            h.complete(3, Observed::Done(Outcome::Data(seen)));
            check(&h, &m).unwrap();
        }
        // After-effect: applied although the client saw an error.
        let mut h = History::new();
        h.invoke(1, 0, pipe("/a", b"x"));
        h.inject(1, Injected::After(ErrorKind::Io));
        h.complete(1, Observed::Done(Outcome::Err(ErrorKind::Io)));
        h.invoke(2, 0, cat("/a"));
        h.complete(2, Observed::Done(Outcome::Data(b"x".to_vec())));
        check(&h, &m).unwrap();
        // Before-effect: must not be applied.
        let mut h = History::new();
        h.invoke(1, 0, pipe("/a", b"x"));
        h.inject(1, Injected::Before(ErrorKind::Io));
        h.complete(1, Observed::Done(Outcome::Err(ErrorKind::Io)));
        h.invoke(2, 0, cat("/a"));
        h.complete(2, Observed::Done(Outcome::Data(b"x".to_vec())));
        assert!(check(&h, &m).is_err());
    }

    #[test]
    fn reductions_keep_real_time_order_for_cancelled_ops() {
        let m = ModelFs::new(Profile::MEMORY);
        // A cancelled write (dropped at step 1) cannot take effect after
        // a read invoked at step 2: seeing nothing and then its data is a
        // violation.
        let mut h = History::new();
        h.invoke(1, 0, pipe("/a", b"x"));
        h.complete(1, Observed::Cancelled);
        h.invoke(2, 0, cat("/a"));
        h.complete(2, Observed::Done(Outcome::Err(ErrorKind::NotFound)));
        h.invoke(3, 0, cat("/a"));
        h.complete(3, Observed::Done(Outcome::Data(b"x".to_vec())));
        assert!(check(&h, &m).is_err());
        // Reads concurrent with a write may see either state, many times.
        let mut h = History::new();
        h.invoke(1, 0, pipe("/a", b"x"));
        for id in 2..6 {
            h.invoke(id, 1, cat("/a"));
        }
        h.complete(1, Observed::Done(Outcome::Unit));
        for (i, seen) in [false, true, true, false].into_iter().enumerate() {
            let out = if seen {
                Outcome::Data(b"x".to_vec())
            } else {
                Outcome::Err(ErrorKind::NotFound)
            };
            h.complete(2 + i as u64, Observed::Done(out));
        }
        check(&h, &m).unwrap();
    }

    #[test]
    fn an_op_that_is_a_no_op_now_may_still_have_an_effect_later() {
        // makedirs(exist_ok) is a no-op while /d exists, but it recreates
        // /d if it runs after the rmdir: the reduction must not place it
        // first just because it changes nothing there.
        let m = ModelFs::new(Profile::MEMORY);
        let mut h = History::new();
        h.invoke(
            1,
            0,
            Call::Mkdir {
                path: "/d".into(),
                parents: true,
            },
        );
        h.complete(1, Observed::Done(Outcome::Unit));
        h.invoke(
            2,
            0,
            Call::Makedirs {
                path: "/d".into(),
                exist_ok: true,
            },
        );
        h.invoke(3, 1, Call::Rmdir("/d".into()));
        h.complete(3, Observed::Done(Outcome::Unit));
        h.invoke(4, 1, Call::Info("/d".into()));
        h.complete(
            4,
            Observed::Done(Outcome::Info(Entry {
                name: "/d".into(),
                dir: true,
                size: 0,
            })),
        );
        h.complete(2, Observed::Done(Outcome::Unit));
        check(&h, &m).unwrap();
    }

    #[test]
    fn injected_before_batch_reports_per_path() {
        let m = ModelFs::new(Profile::MEMORY);
        let mut h = History::new();
        h.invoke(1, 0, Call::RmMany(vec!["/a".into(), "/b".into()]));
        h.inject(1, Injected::Before(ErrorKind::Throttled));
        h.complete(
            1,
            Observed::Done(Outcome::Multi(vec![
                Err(ErrorKind::Throttled),
                Err(ErrorKind::Throttled),
            ])),
        );
        check(&h, &m).unwrap();
    }
}
