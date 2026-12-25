//! `fsfast._core`: the PyO3 extension module behind fsfast's
//! fsspec-compatible Python classes (docs/PLAN.md §4.4).
//!
//! The data path is Rust end to end. Python's fsspec classes
//! (`python/fsfast/`) are thin shells: every public sync method calls a
//! [`RustFileSystem`] method that releases the interpreter and drives the
//! Rust future directly on the calling thread (no `fsspec.asyn.sync()`, no
//! event-loop hop), and every async `_method` awaits an asyncio future
//! resolved by the bridge in `runtime`. File objects ([`RustReader`],
//! [`RustWriter`]) wrap the engine's readahead reader and a buffered write
//! handle, so `read`/`readinto`/`write` never go through Python caches.
//!
//! Module layout:
//! * `runtime` — the process-wide tokio runtime, fork safety, the sync
//!   (`block_on` with signal checks) and async bridges.
//! * `gate` — the fork gate: `os.fork()` waits for backend code in progress.
//! * `generations` — values that belong to one process and are made anew in
//!   a forked child.
//! * `registry` — compiled-in backends and `make_filesystem`.
//! * `record` — workload trace recording (`fsfast.tuning.record`).
//! * `ext` — backend-specific methods (`RustFileSystem.call`).
//! * `filesystem` / `ops` — `RustFileSystem` and its operations.
//! * `file` — `RustReader` / `RustWriter`.
//! * `knobs` — per-open values (`block_size`, `cache_type`, ...) and
//!   whether the caller set them or a default applied.
//! * `convert`, `buffer`, `errors`, `out` — conversions, the buffer
//!   protocol, exception mapping and result conversion.
//!
//! The module is declared free-threading safe (`gil_used = false`): all
//! state is `Send + Sync`, pyclasses are `frozen` with interior mutexes that
//! are only locked while detached from the interpreter.

#![warn(missing_docs)]

mod buffer;
mod convert;
mod errors;
mod ext;
mod file;
mod filesystem;
mod gate;
mod generations;
mod knobs;
mod ops;
mod out;
mod owned;
mod record;
mod registry;
mod runtime;
#[cfg(feature = "sim")]
mod sim;

use pyo3::prelude::*;
use pyo3::types::PyDict;

pub use errors::PreconditionFailed;
pub use file::{LineIter, RustReader, RustWriter};
pub use filesystem::RustFileSystem;

/// Evaluate the named failpoint (docs/DST_PLAN.md section 8.7, Tier C):
/// nothing at all unless the test-only `sim` feature is on. Call sites
/// must be detached from the interpreter when the point may pause (a
/// parked thread holding the interpreter lock would stop every Python
/// thread); attached sites are documented as count-only.
#[inline(always)]
pub(crate) fn failpoint(name: &'static str) {
    #[cfg(feature = "sim")]
    {
        // Errors are ignored: bridge points only park, sleep, count or panic.
        let _ = fsfast_sim::failpoint::eval(name);
    }
    #[cfg(not(feature = "sim"))]
    let _ = name;
}

/// Guard of a watched blocking operation (`sim` builds: see
/// `fsfast_sim::watchdog`; otherwise nothing).
#[cfg(feature = "sim")]
pub(crate) type WatchGuard = fsfast_sim::watchdog::Guard;
/// Guard of a watched blocking operation (nothing without `sim`: a
/// zero-sized value, so callers bind it the same way in every build).
#[cfg(not(feature = "sim"))]
pub(crate) struct WatchGuard;

/// Mark a blocking bridge operation for the watchdog (`sim` builds only).
#[inline(always)]
pub(crate) fn watch(label: &'static str) -> WatchGuard {
    #[cfg(feature = "sim")]
    {
        fsfast_sim::watchdog::begin(|| label.to_owned())
    }
    #[cfg(not(feature = "sim"))]
    {
        let _ = label;
        WatchGuard
    }
}

/// Protocol names served by the backends compiled into this build.
#[pyfunction]
fn available_protocols() -> Vec<&'static str> {
    registry::available()
}

/// Diagnostics about the shared runtime: `{"pid", "workers",
/// "alive_tasks"}` (builds the runtime if needed).
#[pyfunction]
fn runtime_info(py: Python<'_>) -> PyResult<Bound<'_, PyDict>> {
    let slot = runtime::runtime();
    let m = slot.handle().metrics();
    let d = PyDict::new(py);
    d.set_item("pid", slot.pid())?;
    d.set_item("workers", m.num_workers())?;
    d.set_item("alive_tasks", m.num_alive_tasks())?;
    Ok(d)
}

/// Fork hook (`os.register_at_fork(before=...)`): wait until no backend
/// code driven by fsfast is running and hold new operations back until the
/// fork is done, so the child inherits no lock held by another thread.
#[pyfunction]
fn _before_fork(py: Python<'_>) {
    runtime::before_fork(py);
}

/// Fork hook (`os.register_at_fork(after_in_parent=...)`): let operations
/// held back by [`_before_fork`] proceed.
#[pyfunction]
fn _after_fork_parent() {
    runtime::after_fork_parent();
}

/// Fork hook (`os.register_at_fork(after_in_child=...)`): reset the fork
/// gate and abandon the parent's runtime so the child builds its own on
/// next use.
#[pyfunction]
fn _after_fork_child() {
    runtime::after_fork_child();
}

/// Register the fork hooks with `os.register_at_fork` where the platform
/// supports forking.
fn register_fork_hook(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let os = py.import("os")?;
    if let Ok(register) = os.getattr("register_at_fork") {
        let kwargs = PyDict::new(py);
        kwargs.set_item("before", m.getattr("_before_fork")?)?;
        kwargs.set_item("after_in_parent", m.getattr("_after_fork_parent")?)?;
        kwargs.set_item("after_in_child", m.getattr("_after_fork_child")?)?;
        register.call((), Some(&kwargs))?;
    }
    Ok(())
}

/// The `fsfast._core` module.
#[pymodule(gil_used = false)]
fn _core(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    runtime::watch_forks();
    errors::init(py)?;
    m.add("__version__", env!("CARGO_PKG_VERSION"))?;
    m.add_class::<RustFileSystem>()?;
    m.add_class::<RustReader>()?;
    m.add_class::<RustWriter>()?;
    m.add_class::<LineIter>()?;
    m.add("PreconditionFailed", py.get_type::<PreconditionFailed>())?;
    m.add_function(wrap_pyfunction!(filesystem::make_filesystem, m)?)?;
    m.add_function(wrap_pyfunction!(available_protocols, m)?)?;
    m.add_function(wrap_pyfunction!(runtime_info, m)?)?;
    m.add_function(wrap_pyfunction!(record::record_start, m)?)?;
    m.add_function(wrap_pyfunction!(record::record_stop, m)?)?;
    m.add_function(wrap_pyfunction!(record::record_active, m)?)?;
    m.add_function(wrap_pyfunction!(_before_fork, m)?)?;
    m.add_function(wrap_pyfunction!(_after_fork_parent, m)?)?;
    m.add_function(wrap_pyfunction!(_after_fork_child, m)?)?;
    register_fork_hook(m)?;
    #[cfg(feature = "sim")]
    sim::register(m)?;
    Ok(())
}
