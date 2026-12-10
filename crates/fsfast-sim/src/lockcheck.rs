//! Lock instrumentation for the Python bridge (docs/DST_PLAN.md section 4.5,
//! "Liveness": the detectors for what virtual time cannot see).
//!
//! A thread blocked on a real lock never reaches quiescence, it just hangs.
//! Locks that production code routes through this module (the bridge's
//! file-object state locks, `fsfast-py/src/owned.rs`) report every
//! acquisition, and the checker turns certain deadlocks into an immediate,
//! named report instead of a hang:
//!
//! * **self-acquire**: a thread waits for a non-reentrant lock it already
//!   holds (the past signal-handler deadlock, docs/STATUS.md);
//! * **inherited across fork**: a forked child waits for a lock held, at
//!   the moment of the fork, by a thread of the parent, which does not
//!   exist in the child (DST_PLAN candidate C1);
//! * **lock-order inversion**: lock B is taken while holding A after A was
//!   taken while holding B somewhere, reported even when it did not
//!   deadlock;
//! * **blocking acquire with the interpreter lock held**: the GIL is a
//!   node in the graph; the bridge's rule is that its mutexes are only
//!   waited for while detached, so a blocking acquire with the GIL held is
//!   reported (the caller passes `gil_held`).
//!
//! Each report carries both stacks (the holder's acquisition and the
//! waiter's). Policy ([`Policy`], `FSFAST_LOCKCHECK=off|report|panic`):
//! certain deadlocks (self-acquire, inherited) panic unless the policy is
//! `off`, since the alternative is a thread that never returns; the other
//! findings are recorded, and also panic under `panic`. Reports can also be
//! appended to a file (`FSFAST_LOCKCHECK_FILE`), which survives a child
//! process that is killed.
//!
//! Test-only: production crates call this only under their `sim` feature.

use std::backtrace::Backtrace;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard, Once};
use std::time::Instant;

/// What the checker does with a finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Policy {
    /// No instrumentation.
    Off = 0,
    /// Record findings; panic only on certain deadlocks.
    Report = 1,
    /// Record findings and panic on every one.
    Panic = 2,
}

/// The kind of a finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    /// A thread waits for a lock it holds.
    SelfAcquire,
    /// A forked child waits for a lock a parent thread held at the fork.
    InheritedAcrossFork,
    /// Two locks taken in both orders.
    OrderInversion,
    /// A blocking acquire while holding the interpreter lock.
    BlockingWithGil,
}

impl Kind {
    /// Short name used in reports.
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::SelfAcquire => "self-acquire",
            Kind::InheritedAcrossFork => "inherited-across-fork",
            Kind::OrderInversion => "order-inversion",
            Kind::BlockingWithGil => "blocking-with-gil",
        }
    }

    fn certain_deadlock(self) -> bool {
        matches!(self, Kind::SelfAcquire | Kind::InheritedAcrossFork)
    }
}

/// One finding.
#[derive(Debug, Clone)]
pub struct Report {
    /// What was found.
    pub kind: Kind,
    /// Human-readable summary naming the lock(s).
    pub message: String,
    /// Where the lock was acquired by its holder (if known).
    pub holder_stack: String,
    /// Where the waiter is.
    pub waiter_stack: String,
}

impl std::fmt::Display for Report {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(f, "lockcheck {}: {}", self.kind.as_str(), self.message)?;
        writeln!(f, "--- holder stack:\n{}", self.holder_stack)?;
        write!(f, "--- waiter stack:\n{}", self.waiter_stack)
    }
}

#[derive(Debug)]
struct Owner {
    thread: u64,
    pid: u32,
    since: Instant,
    stack: String,
}

#[derive(Debug, Default)]
struct State {
    names: BTreeMap<u64, &'static str>,
    owners: BTreeMap<u64, Owner>,
    /// Waiters: lock -> (thread, since, stack).
    waiters: BTreeMap<u64, Vec<(u64, Instant)>>,
    /// Observed orders `held -> acquired`, with the stack of the first time.
    edges: BTreeMap<(u64, u64), String>,
    reported: BTreeSet<(Kind, u64, u64)>,
    reports: Vec<Report>,
}

static STATE: LazyLock<Mutex<State>> = LazyLock::new(|| Mutex::new(State::default()));
static POLICY: AtomicU8 = AtomicU8::new(Policy::Off as u8);
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
static ENV: Once = Once::new();

thread_local! {
    static THREAD: u64 = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    static HELD: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
}

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

fn thread_id() -> u64 {
    THREAD.try_with(|t| *t).unwrap_or(u64::MAX)
}

fn init_from_env() {
    ENV.call_once(|| {
        if let Ok(v) = std::env::var("FSFAST_LOCKCHECK") {
            let p = match v.trim() {
                "off" | "0" | "" => Policy::Off,
                "panic" => Policy::Panic,
                _ => Policy::Report,
            };
            POLICY.store(p as u8, Ordering::Release);
        }
    });
}

/// The current policy.
pub fn policy() -> Policy {
    init_from_env();
    match POLICY.load(Ordering::Acquire) {
        0 => Policy::Off,
        1 => Policy::Report,
        _ => Policy::Panic,
    }
}

/// Set the policy (overrides `FSFAST_LOCKCHECK`).
pub fn set_policy(p: Policy) {
    init_from_env();
    POLICY.store(p as u8, Ordering::Release);
}

/// Whether instrumentation is on.
pub fn enabled() -> bool {
    policy() != Policy::Off
}

/// A new lock id named `name` (names need not be unique).
pub fn register(name: &'static str) -> u64 {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    if enabled() {
        state().names.insert(id, name);
    }
    id
}

/// Forget lock `id` (its owner dropped it).
pub fn unregister(id: u64) {
    if enabled() {
        let mut s = state();
        s.names.remove(&id);
        s.owners.remove(&id);
        s.waiters.remove(&id);
    }
}

fn name_of(s: &State, id: u64) -> String {
    format!("{}#{id}", s.names.get(&id).copied().unwrap_or("lock"))
}

fn stack() -> String {
    Backtrace::force_capture().to_string()
}

fn record(s: &mut State, key: (Kind, u64, u64), report: Report) -> Option<Report> {
    if !s.reported.insert(key) {
        return None;
    }
    if let Ok(path) = std::env::var("FSFAST_LOCKCHECK_FILE")
        && let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
    {
        let _ = writeln!(f, "pid {}: {report}\n", std::process::id());
    }
    eprintln!(
        "fsfast lockcheck {}: {}",
        report.kind.as_str(),
        report.message
    );
    s.reports.push(report.clone());
    Some(report)
}

/// About to acquire `id`. `blocking` is false for a `try_lock`, `gil_held`
/// whether the calling thread holds the interpreter lock. Returns the
/// finding, if any, after applying the policy (it panics for certain
/// deadlocks and, under [`Policy::Panic`], for every finding).
pub fn before_acquire(id: u64, blocking: bool, gil_held: bool) -> Option<Report> {
    if !enabled() {
        return None;
    }
    let me = thread_id();
    let pid = std::process::id();
    let mut found = None;
    {
        let mut s = state();
        if blocking {
            if let Some(o) = s.owners.get(&id) {
                if o.pid != pid {
                    let msg = format!(
                        "{} is held by thread {} of process {} (acquired {:?} ago), which does not \
                         exist in this forked child (pid {pid}); waiting for it never returns",
                        name_of(&s, id),
                        o.thread,
                        o.pid,
                        o.since.elapsed()
                    );
                    let holder = o.stack.clone();
                    found = record(
                        &mut s,
                        (Kind::InheritedAcrossFork, id, 0),
                        Report {
                            kind: Kind::InheritedAcrossFork,
                            message: msg,
                            holder_stack: holder,
                            waiter_stack: stack(),
                        },
                    );
                } else if o.thread == me {
                    let msg = format!(
                        "thread {me} waits for {}, which it already holds (non-reentrant)",
                        name_of(&s, id)
                    );
                    let holder = o.stack.clone();
                    found = record(
                        &mut s,
                        (Kind::SelfAcquire, id, me),
                        Report {
                            kind: Kind::SelfAcquire,
                            message: msg,
                            holder_stack: holder,
                            waiter_stack: stack(),
                        },
                    );
                }
            }
            if found.is_none() && gil_held {
                let msg = format!(
                    "blocking acquire of {} while holding the interpreter lock (GIL -> lock edge; \
                     the bridge waits for its locks detached)",
                    name_of(&s, id)
                );
                found = record(
                    &mut s,
                    (Kind::BlockingWithGil, id, 0),
                    Report {
                        kind: Kind::BlockingWithGil,
                        message: msg,
                        holder_stack: String::new(),
                        waiter_stack: stack(),
                    },
                );
            }
        }
        if found.is_none() {
            let held: Vec<u64> = HELD.with(|h| h.borrow().clone());
            for h in held {
                if h == id {
                    continue;
                }
                if let Some(first) = s.edges.get(&(id, h)).cloned() {
                    let msg = format!(
                        "lock-order inversion: {} taken while holding {}, and the opposite order \
                         was seen before",
                        name_of(&s, id),
                        name_of(&s, h)
                    );
                    found = record(
                        &mut s,
                        (Kind::OrderInversion, id.min(h), id.max(h)),
                        Report {
                            kind: Kind::OrderInversion,
                            message: msg,
                            holder_stack: first,
                            waiter_stack: stack(),
                        },
                    );
                    if found.is_some() {
                        break;
                    }
                }
                s.edges.entry((h, id)).or_insert_with(stack);
            }
        }
        if blocking {
            s.waiters.entry(id).or_default().push((me, Instant::now()));
        }
    }
    if let Some(r) = &found
        && (r.kind.certain_deadlock() || policy() == Policy::Panic)
    {
        if blocking {
            done_waiting(id);
        }
        panic!("{r}");
    }
    found
}

fn done_waiting(id: u64) {
    let me = thread_id();
    let mut s = state();
    if let Some(w) = s.waiters.get_mut(&id) {
        if let Some(i) = w.iter().position(|(t, _)| *t == me) {
            w.swap_remove(i);
        }
        if w.is_empty() {
            s.waiters.remove(&id);
        }
    }
}

/// `id` was acquired (after [`before_acquire`]; `blocking` as given there).
pub fn acquired(id: u64, blocking: bool) {
    if !enabled() {
        return;
    }
    if blocking {
        done_waiting(id);
    }
    HELD.with(|h| h.borrow_mut().push(id));
    let owner = Owner {
        thread: thread_id(),
        pid: std::process::id(),
        since: Instant::now(),
        stack: stack(),
    };
    state().owners.insert(id, owner);
}

/// `id` was released.
pub fn released(id: u64) {
    if !enabled() {
        return;
    }
    let _ = HELD.try_with(|h| {
        let mut h = h.borrow_mut();
        if let Some(i) = h.iter().rposition(|x| *x == id) {
            h.remove(i);
        }
    });
    state().owners.remove(&id);
}

/// Findings so far.
pub fn reports() -> Vec<Report> {
    state().reports.clone()
}

/// Forget findings and observed orders (owners and waiters are kept).
pub fn clear() {
    let mut s = state();
    s.reports.clear();
    s.reported.clear();
    s.edges.clear();
}

/// A snapshot for watchdog case files: who holds what, who waits.
pub fn snapshot() -> String {
    let s = state();
    let mut out = String::new();
    for (id, o) in &s.owners {
        out.push_str(&format!(
            "held: {} by thread {} pid {} for {:?}\n{}\n",
            name_of(&s, *id),
            o.thread,
            o.pid,
            o.since.elapsed(),
            o.stack
        ));
    }
    for (id, ws) in &s.waiters {
        for (t, since) in ws {
            out.push_str(&format!(
                "waiting: thread {t} for {} since {:?}\n",
                name_of(&s, *id),
                since.elapsed()
            ));
        }
    }
    out
}

/// Waits longer than `min` right now: `(lock name, thread, waited)`.
pub fn long_waits(min: std::time::Duration) -> Vec<(String, u64, std::time::Duration)> {
    let s = state();
    let mut out = Vec::new();
    for (id, ws) in &s.waiters {
        for (t, since) in ws {
            let d = since.elapsed();
            if d >= min {
                out.push((name_of(&s, *id), *t, d));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // Policy is process-global; these tests only ever turn it on.

    #[test]
    fn self_acquire_panics_with_both_stacks() {
        set_policy(Policy::Report);
        let id = register("t.self");
        before_acquire(id, true, false);
        acquired(id, true);
        let r = std::panic::catch_unwind(|| before_acquire(id, true, false));
        let msg = *r.unwrap_err().downcast::<String>().unwrap();
        assert!(msg.contains("self-acquire"), "{msg}");
        assert!(msg.contains("t.self#"), "{msg}");
        released(id);
        // A try_lock is never a deadlock.
        acquired(id, false);
        assert!(before_acquire(id, false, false).is_none());
        released(id);
        unregister(id);
    }

    #[test]
    fn order_inversion_is_reported_without_deadlock() {
        set_policy(Policy::Report);
        let a = register("t.a");
        let b = register("t.b");
        before_acquire(a, true, false);
        acquired(a, true);
        before_acquire(b, true, false);
        acquired(b, true);
        released(b);
        released(a);
        before_acquire(b, true, false);
        acquired(b, true);
        let r = before_acquire(a, true, false).expect("inversion");
        assert_eq!(r.kind, Kind::OrderInversion);
        acquired(a, true);
        released(a);
        released(b);
        assert!(reports().iter().any(|r| r.kind == Kind::OrderInversion));
    }

    #[test]
    fn blocking_with_gil_is_reported() {
        set_policy(Policy::Report);
        let id = register("t.gil");
        let r = before_acquire(id, true, true).expect("gil");
        assert_eq!(r.kind, Kind::BlockingWithGil);
        acquired(id, true);
        released(id);
        assert!(
            before_acquire(id, false, true).is_none(),
            "try_lock is fine"
        );
    }
}
