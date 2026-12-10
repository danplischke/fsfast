//! Named failpoints for the tiers that cannot be deterministic
//! (docs/DST_PLAN.md section 8.7, Tier C; Phase 1 "Python and CLI cheap
//! tier").
//!
//! A failpoint is a named place in production code (`py.reader.run.locked`,
//! `sim.ls.after`, ...) where a test can park a thread, inject an error,
//! add a delay or panic. Production crates call it through a macro that
//! compiles to nothing unless their test-only `sim` feature is on (see
//! `crates/fsfast-py/src/failpoint.rs`), so wheels and release binaries
//! contain no failpoint code at all.
//!
//! Unlike the simulator's worlds, failpoints run on real threads: a test
//! parks thread A at a point ([`Spec`] `pause`), waits until it is parked
//! ([`wait_parked`]), acts from thread B (fork, cancel, close, mutate), and
//! releases A ([`release`]). That positions a race exactly instead of
//! "fork 40 times and hope". Decisions that are random (`25%error(io)`)
//! come from a per-point stream derived from one seed ([`set_seed`]), so a
//! run that makes the same calls in the same order makes the same
//! decisions.
//!
//! Configuration: [`configure`] / [`reset`] from tests, or the environment
//! at first use: `FSFAST_FAILPOINTS="name=spec;name=spec"` and
//! `FSFAST_FAILPOINT_SEED=<u64>`.
//!
//! Spec grammar: `off` | `[N*][P%]action[(arg)]` with action one of
//! `pause`, `panic`, `count` (record only), `sleep(ms)`, `error(kind)`
//! (`kind` as in [`parse_kind`]; default `io`). `N*` limits the number of
//! times the action fires (after that the point only counts); `P%` fires
//! with probability P (seeded).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, LazyLock, Mutex, MutexGuard, Once};
use std::time::{Duration, Instant};

use fsfast_core::{Error, ErrorKind};

use crate::rng::{SimRng, derive};

/// What a failpoint does when it fires.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Action {
    /// Record the hit only.
    Count,
    /// Park the thread (or task) until [`release`].
    Pause,
    /// Return an error of this kind to the call site.
    Error(ErrorKind),
    /// Sleep this long.
    Sleep(Duration),
    /// Panic.
    Panic,
}

/// A parsed failpoint configuration.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spec {
    /// The action.
    pub action: Action,
    /// Fire at most this many times (`None`: unlimited).
    pub limit: Option<u64>,
    /// Fire with this probability (seeded per point).
    pub prob: f64,
}

#[derive(Debug)]
struct Point {
    spec: Option<Spec>,
    hits: u64,
    fired: u64,
    parked: u64,
    /// Bumped by [`release`]: a parked hit waits until it changes.
    generation: u64,
    rng: SimRng,
}

#[derive(Debug, Default)]
struct Registry {
    points: BTreeMap<String, Point>,
    seed: u64,
}

impl Registry {
    fn point(&mut self, name: &str) -> &mut Point {
        let seed = self.seed;
        self.points.entry(name.to_owned()).or_insert_with(|| Point {
            spec: None,
            hits: 0,
            fired: 0,
            parked: 0,
            generation: 0,
            rng: SimRng::new(derive(seed, name)),
        })
    }
}

static REGISTRY: LazyLock<Mutex<Registry>> = LazyLock::new(|| Mutex::new(Registry::default()));
static CHANGED: Condvar = Condvar::new();
/// Fast path: nothing configured and nothing counted, so a hit does no
/// locking at all.
static ARMED: AtomicBool = AtomicBool::new(false);
static ENV: Once = Once::new();

fn reg() -> MutexGuard<'static, Registry> {
    REGISTRY.lock().unwrap_or_else(|e| e.into_inner())
}

fn init_from_env() {
    ENV.call_once(|| {
        if let Ok(seed) = std::env::var("FSFAST_FAILPOINT_SEED")
            && let Ok(s) = seed.trim().parse::<u64>()
        {
            set_seed(s);
        }
        if let Ok(v) = std::env::var("FSFAST_FAILPOINTS") {
            for item in v.split(';').filter(|s| !s.trim().is_empty()) {
                match item.split_once('=') {
                    Some((name, spec)) => {
                        if let Err(e) = configure(name.trim(), spec.trim()) {
                            eprintln!("fsfast: FSFAST_FAILPOINTS: {e}");
                        }
                    }
                    None => eprintln!("fsfast: FSFAST_FAILPOINTS: missing '=' in {item:?}"),
                }
            }
        }
    });
}

/// Parse an [`ErrorKind`] name: the variant name in snake case
/// (`not_found`, `io`, `timeout`, `connection_failed`, ...).
pub fn parse_kind(s: &str) -> Option<ErrorKind> {
    use ErrorKind::*;
    Some(
        match s.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "not_found" | "notfound" => NotFound,
            "permission_denied" => PermissionDenied,
            "already_exists" => AlreadyExists,
            "is_a_directory" => IsADirectory,
            "not_a_directory" => NotADirectory,
            "directory_not_empty" => DirectoryNotEmpty,
            "invalid_input" => InvalidInput,
            "unsupported" => Unsupported,
            "timeout" => Timeout,
            "precondition_failed" => PreconditionFailed,
            "throttled" => Throttled,
            "connection_failed" | "connection" => ConnectionFailed,
            "protocol" => Protocol,
            "io" | "" => Io,
            "cancelled" => Cancelled,
            "other" => Other,
            _ => return None,
        },
    )
}

/// Parse a spec string (module docs); `Ok(None)` for `off`.
pub fn parse(spec: &str) -> Result<Option<Spec>, String> {
    let mut s = spec.trim();
    if s.is_empty() || s == "off" {
        return Ok(None);
    }
    let mut limit = None;
    if let Some((n, rest)) = s.split_once('*') {
        limit = Some(
            n.trim()
                .parse::<u64>()
                .map_err(|_| format!("bad count in failpoint spec {spec:?}"))?,
        );
        s = rest.trim();
    }
    let mut prob = 1.0;
    if let Some((p, rest)) = s.split_once('%') {
        let p: f64 = p
            .trim()
            .parse()
            .map_err(|_| format!("bad probability in failpoint spec {spec:?}"))?;
        if !(0.0..=100.0).contains(&p) {
            return Err(format!("probability out of range in {spec:?}"));
        }
        prob = p / 100.0;
        s = rest.trim();
    }
    let (name, arg) = match s.split_once('(') {
        Some((n, a)) => (
            n.trim(),
            Some(
                a.strip_suffix(')')
                    .ok_or_else(|| format!("missing ')' in failpoint spec {spec:?}"))?
                    .trim(),
            ),
        ),
        None => (s, None),
    };
    let action = match name {
        "count" => Action::Count,
        "pause" => Action::Pause,
        "panic" => Action::Panic,
        "sleep" => {
            let ms: u64 = arg
                .unwrap_or("")
                .parse()
                .map_err(|_| format!("sleep needs milliseconds in {spec:?}"))?;
            Action::Sleep(Duration::from_millis(ms))
        }
        "error" | "return" => Action::Error(
            parse_kind(arg.unwrap_or("io"))
                .ok_or_else(|| format!("unknown error kind in {spec:?}"))?,
        ),
        other => return Err(format!("unknown failpoint action {other:?} in {spec:?}")),
    };
    Ok(Some(Spec {
        action,
        limit,
        prob,
    }))
}

/// Configure point `name` (`"off"` disarms it; counters are kept).
pub fn configure(name: &str, spec: &str) -> Result<(), String> {
    let spec = parse(spec)?;
    let mut g = reg();
    g.point(name).spec = spec;
    ARMED.store(true, Ordering::Release);
    drop(g);
    CHANGED.notify_all();
    Ok(())
}

/// Count hits of every point from now on, even unconfigured ones.
pub fn count_all() {
    ARMED.store(true, Ordering::Release);
}

/// Seed the random decisions; resets every point's stream.
pub fn set_seed(seed: u64) {
    let mut g = reg();
    g.seed = seed;
    for (name, p) in g.points.iter_mut() {
        p.rng = SimRng::new(derive(seed, name));
    }
}

/// Disarm and forget every point, releasing any parked thread.
pub fn reset() {
    let mut g = reg();
    for p in g.points.values_mut() {
        p.spec = None;
        p.generation += 1;
    }
    let seed = g.seed;
    g.points.retain(|_, p| p.parked > 0);
    for (name, p) in g.points.iter_mut() {
        p.hits = 0;
        p.fired = 0;
        p.rng = SimRng::new(derive(seed, name));
    }
    drop(g);
    CHANGED.notify_all();
}

/// Release every thread or task parked at `name` now (the spec stays: a
/// later hit parks again unless its limit is used up).
pub fn release(name: &str) {
    let mut g = reg();
    g.point(name).generation += 1;
    drop(g);
    CHANGED.notify_all();
}

/// Hits of `name` so far (fired or not).
pub fn hits(name: &str) -> u64 {
    reg().points.get(name).map_or(0, |p| p.hits)
}

/// Times the action of `name` fired.
pub fn fired(name: &str) -> u64 {
    reg().points.get(name).map_or(0, |p| p.fired)
}

/// Threads or tasks parked at `name` right now.
pub fn parked(name: &str) -> u64 {
    reg().points.get(name).map_or(0, |p| p.parked)
}

/// Wait (blocking, up to `timeout`) until at least `n` are parked at
/// `name`. Returns whether that happened.
pub fn wait_parked(name: &str, n: u64, timeout: Duration) -> bool {
    let end = Instant::now() + timeout;
    let mut g = reg();
    loop {
        if g.points.get(name).is_some_and(|p| p.parked >= n) {
            return true;
        }
        let now = Instant::now();
        if now >= end {
            return false;
        }
        g = CHANGED
            .wait_timeout(g, end - now)
            .unwrap_or_else(|e| e.into_inner())
            .0;
    }
}

/// Wait until `name` has been hit at least `n` times.
pub fn wait_hits(name: &str, n: u64, timeout: Duration) -> bool {
    let end = Instant::now() + timeout;
    let mut g = reg();
    loop {
        if g.points.get(name).is_some_and(|p| p.hits >= n) {
            return true;
        }
        let now = Instant::now();
        if now >= end {
            return false;
        }
        g = CHANGED
            .wait_timeout(g, end - now)
            .unwrap_or_else(|e| e.into_inner())
            .0;
    }
}

/// One line per known point: `(name, spec, hits, fired, parked)`.
pub fn list() -> Vec<(String, String, u64, u64, u64)> {
    reg()
        .points
        .iter()
        .map(|(n, p)| {
            (
                n.clone(),
                p.spec
                    .map_or_else(|| "off".to_owned(), |s| format!("{s:?}")),
                p.hits,
                p.fired,
                p.parked,
            )
        })
        .collect()
}

/// The decision of one hit: what to do now (`None`: nothing), plus the
/// generation to wait past for a pause.
fn decide(name: &str) -> Option<(Action, u64)> {
    init_from_env();
    if !ARMED.load(Ordering::Acquire) {
        return None;
    }
    let mut g = reg();
    let p = g.point(name);
    p.hits += 1;
    let fire = match p.spec {
        None => None,
        Some(spec) => {
            let within = spec.limit.is_none_or(|l| p.fired < l);
            let lucky = spec.prob >= 1.0 || p.rng.chance(spec.prob);
            (within && lucky).then_some(spec.action)
        }
    };
    if fire.is_some() {
        p.fired += 1;
    }
    let generation = p.generation;
    if matches!(fire, Some(Action::Pause)) {
        p.parked += 1;
    }
    drop(g);
    CHANGED.notify_all();
    fire.map(|a| (a, generation))
}

fn unpark(name: &str) {
    let mut g = reg();
    if let Some(p) = g.points.get_mut(name) {
        p.parked = p.parked.saturating_sub(1);
    }
    drop(g);
    CHANGED.notify_all();
}

fn injected(name: &str, kind: ErrorKind) -> Error {
    Error::new(
        kind,
        format!("failpoint {name}: injected {}", kind.as_str()),
    )
}

/// Evaluate point `name` on a thread that may block (sync code).
pub fn eval(name: &str) -> Result<(), Error> {
    let Some((action, generation)) = decide(name) else {
        return Ok(());
    };
    match action {
        Action::Count => Ok(()),
        Action::Pause => {
            let mut g = reg();
            while g
                .points
                .get(name)
                .is_some_and(|p| p.generation == generation)
            {
                g = CHANGED.wait(g).unwrap_or_else(|e| e.into_inner());
            }
            drop(g);
            unpark(name);
            Ok(())
        }
        Action::Error(kind) => Err(injected(name, kind)),
        Action::Sleep(d) => {
            std::thread::sleep(d);
            Ok(())
        }
        Action::Panic => panic!("failpoint {name}: injected panic"),
    }
}

/// Evaluate point `name` in async code: a pause or a sleep yields to the
/// runtime instead of blocking a worker thread.
pub async fn eval_async(name: &str) -> Result<(), Error> {
    let Some((action, generation)) = decide(name) else {
        return Ok(());
    };
    match action {
        Action::Count => Ok(()),
        Action::Pause => {
            // A parked task polls the release generation; 1 ms is far
            // below anything the tests measure and needs no waker
            // plumbing through the registry.
            let _unpark = Unpark(name);
            while reg()
                .points
                .get(name)
                .is_some_and(|p| p.generation == generation)
            {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            Ok(())
        }
        Action::Error(kind) => Err(injected(name, kind)),
        Action::Sleep(d) => {
            tokio::time::sleep(d).await;
            Ok(())
        }
        Action::Panic => panic!("failpoint {name}: injected panic"),
    }
}

/// Decrements the parked count when a paused task finishes or is dropped
/// (cancelled while parked).
struct Unpark<'a>(&'a str);

impl Drop for Unpark<'_> {
    fn drop(&mut self) {
        unpark(self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The registry is process-global: every test uses its own names.

    #[test]
    fn parses_specs() {
        assert_eq!(parse("off").unwrap(), None);
        let s = parse("2*50%error(timeout)").unwrap().unwrap();
        assert_eq!(s.action, Action::Error(ErrorKind::Timeout));
        assert_eq!(s.limit, Some(2));
        assert!((s.prob - 0.5).abs() < 1e-9);
        assert_eq!(
            parse("sleep(5)").unwrap().unwrap().action,
            Action::Sleep(Duration::from_millis(5))
        );
        assert_eq!(
            parse("error").unwrap().unwrap().action,
            Action::Error(ErrorKind::Io)
        );
        assert!(parse("explode").is_err());
        assert!(parse("error(nope)").is_err());
        assert!(parse("x*pause").is_err());
        assert!(parse("200%pause").is_err());
    }

    #[test]
    fn error_fires_limited_times() {
        configure("t.err", "2*error(not_found)").unwrap();
        assert_eq!(
            eval("t.err").unwrap_err().kind(),
            ErrorKind::NotFound,
            "first hit fires"
        );
        assert!(eval("t.err").is_err());
        assert!(eval("t.err").is_ok(), "limit reached");
        assert_eq!(hits("t.err"), 3);
        assert_eq!(fired("t.err"), 2);
    }

    #[test]
    fn pause_parks_until_released() {
        configure("t.pause", "1*pause").unwrap();
        let h = std::thread::spawn(|| eval("t.pause"));
        assert!(wait_parked("t.pause", 1, Duration::from_secs(5)));
        assert!(!h.is_finished());
        release("t.pause");
        h.join().unwrap().unwrap();
        assert_eq!(parked("t.pause"), 0);
        // The limit is used up: the next hit passes.
        eval("t.pause").unwrap();
    }

    #[test]
    fn async_pause_parks_until_released() {
        configure("t.apause", "pause").unwrap();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let h = rt.spawn(async { eval_async("t.apause").await });
        assert!(wait_parked("t.apause", 1, Duration::from_secs(5)));
        release("t.apause");
        rt.block_on(h).unwrap().unwrap();
        assert_eq!(parked("t.apause"), 0);
        configure("t.apause", "off").unwrap();
    }

    #[test]
    fn probabilities_are_seeded_per_point() {
        let run = |seed| {
            set_seed(seed);
            configure("t.prob", "50%error").unwrap();
            (0..64).map(|_| eval("t.prob").is_err()).collect::<Vec<_>>()
        };
        // Other tests may reseed concurrently; compare two runs made back
        // to back under one seed only when no reseed happened in between.
        let a = run(7);
        let b = run(7);
        if a != b {
            // A concurrent `set_seed` from another test: not a failure of
            // determinism, rerun once.
            assert_eq!(run(7), run(7));
        }
        assert!(a.iter().any(|x| *x) && a.iter().any(|x| !*x));
        configure("t.prob", "off").unwrap();
    }
}
