//! Test-only Python API of the `sim` feature (docs/DST_PLAN.md sections
//! 8.7 and 8.8, Phase 1 "Python and CLI cheap tier"). Never compiled into
//! a wheel.
//!
//! * `make_filesystem("sim", {...})` builds an `fsfast_sim::hostfs::HostFs`
//!   (registered in [`crate::registry`]); `python/fsfast/_sim.py` wraps it
//!   as `SimFileSystem` / `SimObjectStoreFileSystem`. Backend extras via
//!   `RustFileSystem.call`: `log`, `clear_log`, `set_faults`, `world`.
//! * `_sim_failpoint*`: named failpoints (`fsfast_sim::failpoint`) at the
//!   sim backend's calls and in the bridge itself (`py.*`, see
//!   [`crate::failpoint`] call sites).
//! * `_sim_lockcheck*`: lock instrumentation of the file-object state locks
//!   (`fsfast_sim::lockcheck`, wired in `owned.rs`).
//! * `_sim_watchdog*`: the wall-clock watchdog for stuck sync calls.
//!
//! Every function that may wait releases the interpreter first.

use std::time::Duration;

use fsfast_core::{Error, Options, Result, Value};
use futures::future::BoxFuture;
use pyo3::prelude::*;
use pyo3::types::PyDict;

use crate::out::PyOut;
use crate::registry::AnyFs;

fn err(e: String) -> PyErr {
    pyo3::exceptions::PyValueError::new_err(e)
}

/// Configure failpoint `name` (spec grammar of `fsfast_sim::failpoint`:
/// `off`, `pause`, `panic`, `count`, `sleep(ms)`, `error(kind)`, with
/// optional `N*` and `P%` prefixes).
#[pyfunction]
fn _sim_failpoint(name: &str, spec: &str) -> PyResult<()> {
    fsfast_sim::failpoint::configure(name, spec).map_err(err)
}

/// Release every thread parked at failpoint `name`.
#[pyfunction]
fn _sim_failpoint_release(name: &str) {
    fsfast_sim::failpoint::release(name);
}

/// Wait until `n` threads are parked at `name` (interpreter released).
#[pyfunction]
#[pyo3(signature = (name, n=1, timeout=10.0))]
fn _sim_failpoint_wait(py: Python<'_>, name: String, n: u64, timeout: f64) -> bool {
    py.detach(|| {
        fsfast_sim::failpoint::wait_parked(&name, n, Duration::from_secs_f64(timeout.max(0.0)))
    })
}

/// Wait until `name` was hit `n` times (interpreter released).
#[pyfunction]
#[pyo3(signature = (name, n=1, timeout=10.0))]
fn _sim_failpoint_wait_hits(py: Python<'_>, name: String, n: u64, timeout: f64) -> bool {
    py.detach(|| {
        fsfast_sim::failpoint::wait_hits(&name, n, Duration::from_secs_f64(timeout.max(0.0)))
    })
}

/// `(hits, fired, parked)` of failpoint `name`.
#[pyfunction]
fn _sim_failpoint_stats(name: &str) -> (u64, u64, u64) {
    (
        fsfast_sim::failpoint::hits(name),
        fsfast_sim::failpoint::fired(name),
        fsfast_sim::failpoint::parked(name),
    )
}

/// Disarm every failpoint and release parked threads; count hits of every
/// point from now on.
#[pyfunction]
fn _sim_failpoints_reset() {
    fsfast_sim::failpoint::reset();
    fsfast_sim::failpoint::count_all();
}

/// Seed the failpoints' random decisions.
#[pyfunction]
fn _sim_failpoint_seed(seed: u64) {
    fsfast_sim::failpoint::set_seed(seed);
}

/// Set the lock-check policy: `"off"`, `"report"` or `"panic"`.
#[pyfunction]
fn _sim_lockcheck(policy: &str) -> PyResult<()> {
    use fsfast_sim::lockcheck::{Policy, set_policy};
    set_policy(match policy {
        "off" => Policy::Off,
        "report" => Policy::Report,
        "panic" => Policy::Panic,
        other => return Err(err(format!("unknown lockcheck policy {other:?}"))),
    });
    Ok(())
}

/// Lock-check findings: `[{"kind", "message", "holder_stack",
/// "waiter_stack"}]`.
#[pyfunction]
fn _sim_lockcheck_reports(py: Python<'_>) -> PyResult<Vec<Bound<'_, PyDict>>> {
    fsfast_sim::lockcheck::reports()
        .into_iter()
        .map(|r| {
            let d = PyDict::new(py);
            d.set_item("kind", r.kind.as_str())?;
            d.set_item("message", r.message)?;
            d.set_item("holder_stack", r.holder_stack)?;
            d.set_item("waiter_stack", r.waiter_stack)?;
            Ok(d)
        })
        .collect()
}

/// Forget lock-check findings.
#[pyfunction]
fn _sim_lockcheck_clear() {
    fsfast_sim::lockcheck::clear();
}

/// Start the watchdog: sync calls running longer than `timeout` seconds
/// get a case file in `case_dir`.
#[pyfunction]
fn _sim_watchdog_start(timeout: f64, case_dir: std::path::PathBuf) {
    fsfast_sim::watchdog::start(Duration::from_secs_f64(timeout.max(0.001)), case_dir);
}

/// Stop the watchdog.
#[pyfunction]
fn _sim_watchdog_stop() {
    fsfast_sim::watchdog::stop();
}

/// Case files the watchdog wrote.
#[pyfunction]
fn _sim_watchdog_cases() -> Vec<std::path::PathBuf> {
    fsfast_sim::watchdog::cases()
}

/// Forget the sim world `name` (instances still using it keep it).
#[pyfunction]
fn _sim_drop_world(name: &str) {
    fsfast_sim::hostfs::drop_world(name);
}

/// Add the `_sim_*` functions to the module.
pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add("_sim_enabled", true)?;
    m.add_function(wrap_pyfunction!(_sim_failpoint, m)?)?;
    m.add_function(wrap_pyfunction!(_sim_failpoint_release, m)?)?;
    m.add_function(wrap_pyfunction!(_sim_failpoint_wait, m)?)?;
    m.add_function(wrap_pyfunction!(_sim_failpoint_wait_hits, m)?)?;
    m.add_function(wrap_pyfunction!(_sim_failpoint_stats, m)?)?;
    m.add_function(wrap_pyfunction!(_sim_failpoints_reset, m)?)?;
    m.add_function(wrap_pyfunction!(_sim_failpoint_seed, m)?)?;
    m.add_function(wrap_pyfunction!(_sim_lockcheck, m)?)?;
    m.add_function(wrap_pyfunction!(_sim_lockcheck_reports, m)?)?;
    m.add_function(wrap_pyfunction!(_sim_lockcheck_clear, m)?)?;
    m.add_function(wrap_pyfunction!(_sim_watchdog_start, m)?)?;
    m.add_function(wrap_pyfunction!(_sim_watchdog_stop, m)?)?;
    m.add_function(wrap_pyfunction!(_sim_watchdog_cases, m)?)?;
    m.add_function(wrap_pyfunction!(_sim_drop_world, m)?)?;
    // Counting is cheap and makes `_sim_failpoint_stats` useful for points
    // nobody armed.
    fsfast_sim::failpoint::count_all();
    Ok(())
}

/// Whether the calling thread holds the interpreter lock.
///
/// The limited API (abi3) has no such query, but the interpreter loading
/// this module exports `PyGILState_Check`; test builds look it up at run
/// time. `false` when it cannot be found.
pub(crate) fn gil_held() -> bool {
    #[cfg(unix)]
    {
        type Check = unsafe extern "C" fn() -> std::os::raw::c_int;
        static CHECK: std::sync::OnceLock<Option<Check>> = std::sync::OnceLock::new();
        let f = CHECK.get_or_init(|| {
            // SAFETY: dlsym with RTLD_DEFAULT and a NUL-terminated name has
            // no preconditions; a null result means "not found".
            let p = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"PyGILState_Check".as_ptr()) };
            if p.is_null() {
                None
            } else {
                // SAFETY: `PyGILState_Check` has exactly this signature
                // (`int PyGILState_Check(void)`) in every CPython 3.x.
                Some(unsafe { std::mem::transmute::<*mut libc::c_void, Check>(p) })
            }
        });
        // SAFETY: `PyGILState_Check` may be called from any thread at any
        // time, with or without the interpreter lock.
        f.is_some_and(|f| unsafe { f() } == 1)
    }
    #[cfg(not(unix))]
    {
        false
    }
}

fn float(opts: &mut Options, name: &str) -> Result<Option<f64>> {
    match opts.remove(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Float(f)) => Ok(Some(f)),
        Some(Value::Int(i)) => Ok(Some(i as f64)),
        Some(other) => Err(Error::invalid_input(format!(
            "sim: {name} must be a number, got {}",
            other.type_name()
        ))),
    }
}

fn entry(e: fsfast_sim::hostfs::LogEntry) -> Value {
    let mut m = std::collections::BTreeMap::new();
    m.insert("seq".to_owned(), Value::Int(e.seq as i64));
    m.insert("op".to_owned(), Value::Str(e.op.to_owned()));
    m.insert(
        "paths".to_owned(),
        Value::List(e.paths.into_iter().map(Value::Str).collect()),
    );
    m.insert("applied".to_owned(), Value::Bool(e.applied));
    m.insert("reported".to_owned(), Value::Str(e.reported));
    m.insert(
        "injected".to_owned(),
        e.injected.map_or(Value::Null, Value::Str),
    );
    Value::Map(m)
}

/// Backend extras of `sim` (`RustFileSystem.call`): `log()`,
/// `clear_log()`, `set_faults(before=, after=, latency_ms=)`, `world()`.
pub(crate) fn ext(
    any: AnyFs,
    method: String,
    mut opts: Options,
) -> BoxFuture<'static, Result<PyOut>> {
    Box::pin(async move {
        let fs = any
            .downcast::<fsfast_sim::hostfs::HostFs>()
            .map_err(|_| Error::new(fsfast_core::ErrorKind::Other, "backend type mismatch"))?;
        let out = match method.as_str() {
            "log" => PyOut::Value(Value::List(fs.log().into_iter().map(entry).collect())),
            "clear_log" => {
                fs.clear_log();
                PyOut::None
            }
            "set_faults" => {
                let before = float(&mut opts, "before")?.unwrap_or(0.0);
                let after = float(&mut opts, "after")?.unwrap_or(0.0);
                let latency = float(&mut opts, "latency_ms")?.map(|f| f.max(0.0) as u64);
                fs.set_faults(before, after, latency);
                PyOut::None
            }
            "world" => PyOut::Str(fs.world().name().to_owned()),
            other => {
                return Err(Error::unsupported(format!("sim has no method {other:?}")));
            }
        };
        if let Some(k) = opts.keys().next() {
            return Err(Error::invalid_input(format!(
                "sim.{method}: unexpected argument {k:?}"
            )));
        }
        Ok(out)
    })
}
