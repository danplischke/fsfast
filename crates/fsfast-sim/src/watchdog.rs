//! A wall-clock watchdog for code that runs on real threads (the Python
//! bridge's sync calls, the CLI): docs/DST_PLAN.md section 4.5, "a
//! wall-clock watchdog ... dumps all Rust stacks and, in the Python tier,
//! all Python stacks, and writes a case file".
//!
//! Instrumented code brackets each blocking operation with [`begin`] (the
//! returned guard ends it). A background thread started by [`start`] looks
//! every 50 ms for operations older than the timeout and, once per
//! operation, writes a case file naming the stuck operation and thread,
//! with the lock checker's snapshot (holders with their acquisition stacks,
//! waiters, long lock waits) and every armed failpoint. Python stacks come
//! from `faulthandler.dump_traceback_later`, armed by the test helper with
//! the same timeout (`tests/python/dst_helpers.py`).
//!
//! Rust cannot capture another thread's stack portably; the holders'
//! acquisition stacks recorded by [`crate::lockcheck`] are what makes a
//! deadlock readable.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

#[derive(Debug)]
struct Op {
    label: String,
    thread: String,
    since: Instant,
    reported: bool,
}

#[derive(Debug, Default)]
struct State {
    ops: BTreeMap<u64, Op>,
    timeout: Option<Duration>,
    dir: Option<PathBuf>,
    cases: Vec<PathBuf>,
}

static STATE: LazyLock<Mutex<State>> = LazyLock::new(|| Mutex::new(State::default()));
static RUNNING: AtomicBool = AtomicBool::new(false);
static ACTIVE: AtomicBool = AtomicBool::new(false);
static NEXT: AtomicU64 = AtomicU64::new(1);

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// An operation in progress; ends when dropped.
#[derive(Debug)]
#[must_use]
pub struct Guard(u64);

impl Drop for Guard {
    fn drop(&mut self) {
        if self.0 != 0 {
            state().ops.remove(&self.0);
        }
    }
}

/// Start an operation labelled `label` on this thread (a no-op guard
/// unless the watchdog is running).
pub fn begin(label: impl FnOnce() -> String) -> Guard {
    if !ACTIVE.load(Ordering::Acquire) {
        return Guard(0);
    }
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let t = std::thread::current();
    let thread = format!("{:?} {}", t.id(), t.name().unwrap_or("?"));
    state().ops.insert(
        id,
        Op {
            label: label(),
            thread,
            since: Instant::now(),
            reported: false,
        },
    );
    Guard(id)
}

/// Start (or reconfigure) the watchdog: operations older than `timeout`
/// get a case file in `dir`.
pub fn start(timeout: Duration, dir: PathBuf) {
    {
        let mut s = state();
        s.timeout = Some(timeout);
        s.dir = Some(dir);
    }
    ACTIVE.store(true, Ordering::Release);
    if RUNNING.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("fsfast-watchdog".into())
        .spawn(|| {
            while RUNNING.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(50));
                scan();
            }
        });
    if spawned.is_err() {
        RUNNING.store(false, Ordering::Release);
    }
}

/// Stop recording new operations (the thread idles).
pub fn stop() {
    ACTIVE.store(false, Ordering::Release);
    state().ops.clear();
}

/// Case files written so far.
pub fn cases() -> Vec<PathBuf> {
    state().cases.clone()
}

/// Operations in progress: `(label, thread, elapsed)`.
pub fn in_progress() -> Vec<(String, String, Duration)> {
    state()
        .ops
        .values()
        .map(|o| (o.label.clone(), o.thread.clone(), o.since.elapsed()))
        .collect()
}

fn scan() {
    let (stuck, dir) = {
        let mut s = state();
        let Some(timeout) = s.timeout else {
            return;
        };
        let mut stuck = Vec::new();
        for (id, o) in s.ops.iter_mut() {
            if !o.reported && o.since.elapsed() >= timeout {
                o.reported = true;
                stuck.push((*id, o.label.clone(), o.thread.clone(), o.since.elapsed()));
            }
        }
        (stuck, s.dir.clone())
    };
    if stuck.is_empty() {
        return;
    }
    let Some(dir) = dir else { return };
    let _ = std::fs::create_dir_all(&dir);
    for (id, label, thread, elapsed) in stuck {
        let path = dir.join(format!("watchdog-{}-{id}.txt", std::process::id()));
        let mut text = format!(
            "fsfast watchdog: operation {label:?} on thread {thread} has run for {elapsed:?}\n\n"
        );
        text.push_str("== operations in progress\n");
        for (l, t, d) in in_progress() {
            text.push_str(&format!("{l:?} on {t} for {d:?}\n"));
        }
        text.push_str("\n== lock waits over 1 s\n");
        for (l, t, d) in crate::lockcheck::long_waits(Duration::from_secs(1)) {
            text.push_str(&format!("thread {t} waits for {l} for {d:?}\n"));
        }
        text.push_str("\n== locks (lockcheck snapshot)\n");
        text.push_str(&crate::lockcheck::snapshot());
        text.push_str("\n== failpoints (name, spec, hits, fired, parked)\n");
        for p in crate::failpoint::list() {
            text.push_str(&format!("{p:?}\n"));
        }
        if let Ok(mut f) = std::fs::File::create(&path) {
            let _ = f.write_all(text.as_bytes());
            eprintln!("fsfast watchdog: case file {}", path.display());
            state().cases.push(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_a_case_file_for_a_stuck_operation() {
        let dir = std::env::temp_dir().join(format!("fsfast-wd-{}", std::process::id()));
        start(Duration::from_millis(100), dir.clone());
        let g = begin(|| "stuck op".to_owned());
        let end = Instant::now() + Duration::from_secs(5);
        while cases().is_empty() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
        }
        drop(g);
        let c = cases();
        assert!(!c.is_empty(), "no case file");
        let text = std::fs::read_to_string(&c[0]).unwrap();
        assert!(text.contains("stuck op"), "{text}");
        stop();
        let _ = std::fs::remove_dir_all(dir);
    }
}
