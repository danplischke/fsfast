//! Workload trace recording from Python (`fsfast.tuning.record`, ADR-0004
//! §8 and step 8): the Python counterpart of `fsf --record`.
//!
//! While a recording is active, every `RustFileSystem` built in this
//! process is wrapped in a [`RecordingFileSystem`] writing to its own file:
//! the first to `path`, the n-th (n > 1) to `path.n`, as `fsf --record`
//! does. The decorator is transparent (results, errors and handles pass
//! through unchanged), and filesystems built before the recording started
//! are not recorded.
//!
//! Compression belongs to the writer that owns the file (ADR-0004 §8): a
//! path ending in `.gz` is written gzip-compressed, streaming, with
//! `flate2`'s pure-Rust backend (already in the dependency tree; no C
//! library enters the wheel).
//!
//! Forks: a child inherits the parent's open trace files. Its writes are
//! dropped (the sink checks the fork generation, no syscall per write), and
//! filesystems the child builds are not recorded, so the parent's traces
//! are never interleaved with the child's.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use fsfast_core::{DynFileSystem, Error, ErrorKind, Result};
use fsfast_engine::tune::trace::{Recorder, RecordingFileSystem};
use parking_lot::Mutex;
use pyo3::prelude::*;

use crate::errors::to_pyerr;
use crate::runtime::fork_generation;

/// One active recording.
struct Active {
    base: PathBuf,
    keep_paths: bool,
    /// Fork generation the recording started in.
    generation: u64,
    /// Files opened so far: path, recorder, the sink's close flag.
    files: Vec<(PathBuf, Arc<Recorder>, Arc<AtomicBool>)>,
}

static ACTIVE: Mutex<Option<Active>> = Mutex::new(None);

/// The trace file sink: buffered, optionally gzip, inert in a forked child.
struct Sink {
    out: Option<Out>,
    generation: u64,
    /// Set before the recorder's final flush: that flush finishes the gzip
    /// stream (writes its trailer) and closes the file.
    close: Arc<AtomicBool>,
}

enum Out {
    Plain(BufWriter<File>),
    Gzip(flate2::write::GzEncoder<BufWriter<File>>),
}

impl Sink {
    fn live(&mut self) -> Option<&mut Out> {
        if fork_generation() != self.generation {
            return None;
        }
        self.out.as_mut()
    }
}

impl Write for Sink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self.live() {
            Some(Out::Plain(w)) => w.write(buf),
            Some(Out::Gzip(w)) => w.write(buf),
            None => Ok(buf.len()),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        let closing = self.close.load(Ordering::Acquire);
        match self.live() {
            None => Ok(()),
            Some(Out::Plain(w)) => w.flush(),
            Some(Out::Gzip(w)) if !closing => w.flush(),
            Some(Out::Gzip(_)) => match self.out.take() {
                Some(Out::Gzip(w)) => w.finish()?.flush(),
                _ => Ok(()),
            },
        }
    }
}

fn io_err(path: &std::path::Path, e: std::io::Error) -> Error {
    Error::from(e).with_path(path.display().to_string())
}

fn start(path: PathBuf, keep_paths: bool) -> Result<()> {
    let mut active = ACTIVE.lock();
    if let Some(a) = active.as_ref()
        && a.generation == fork_generation()
    {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            format!(
                "a trace recording to {} is already active",
                a.base.display()
            ),
        ));
    }
    *active = Some(Active {
        base: path,
        keep_paths,
        generation: fork_generation(),
        files: Vec::new(),
    });
    Ok(())
}

fn stop() -> Result<Vec<(String, u64)>> {
    let Some(a) = ACTIVE.lock().take() else {
        return Ok(Vec::new());
    };
    if a.generation != fork_generation() {
        // The parent's recording: its files are the parent's to finish.
        return Ok(Vec::new());
    }
    let mut out = Vec::with_capacity(a.files.len());
    let mut first_err = None;
    for (path, rec, close) in &a.files {
        close.store(true, Ordering::Release);
        if let Err(e) = rec.finish() {
            first_err.get_or_insert_with(|| io_err(path, e));
        }
        out.push((path.display().to_string(), rec.events()));
    }
    match first_err {
        Some(e) => Err(e),
        None => Ok(out),
    }
}

fn raise<T>(py: Python<'_>, r: Result<T>) -> PyResult<T> {
    r.map_err(|e| to_pyerr(py, &e))
}

/// Wrap a freshly built backend in a recorder if a recording is active in
/// this process (not inherited across a fork).
pub(crate) fn wrap(protocol: &str, fs: DynFileSystem) -> Result<DynFileSystem> {
    let mut guard = ACTIVE.lock();
    let Some(a) = guard.as_mut() else {
        return Ok(fs);
    };
    let generation = fork_generation();
    if a.generation != generation {
        return Ok(fs);
    }
    let path = if a.files.is_empty() {
        a.base.clone()
    } else {
        let mut p = a.base.clone().into_os_string();
        p.push(format!(".{}", a.files.len() + 1));
        PathBuf::from(p)
    };
    // dst-allow(local-files): the trace file is a recording output, not backend I/O.
    let file = File::create(&path).map_err(|e| io_err(&path, e))?;
    let buffered = BufWriter::new(file);
    // From the base path, so `trace.gz.2` is compressed like `trace.gz`.
    let gzip = a.base.extension().is_some_and(|e| e == "gz");
    let close = Arc::new(AtomicBool::new(false));
    let sink = Sink {
        out: Some(if gzip {
            Out::Gzip(flate2::write::GzEncoder::new(
                buffered,
                flate2::Compression::default(),
            ))
        } else {
            Out::Plain(buffered)
        }),
        generation,
        close: close.clone(),
    };
    let rec = Recorder::new(Box::new(sink), protocol, None, a.keep_paths)
        .map_err(|e| io_err(&path, e))?;
    a.files.push((path, rec.clone(), close));
    Ok(Arc::new(RecordingFileSystem::from_arc(fs, rec)))
}

/// Start recording every filesystem built from now on into a workload
/// trace at `path` (`path.n` for the n-th, n > 1); `.gz` compresses.
/// Raises `ValueError` if a recording is already active.
#[pyfunction]
#[pyo3(signature = (path, keep_paths=false))]
pub(crate) fn record_start(py: Python<'_>, path: PathBuf, keep_paths: bool) -> PyResult<()> {
    raise(py, start(path, keep_paths))
}

/// Stop the active recording: write each trace's end line and close its
/// file. Returns `[(file, events), ...]` in the order the files were
/// opened (empty if nothing was recording). Filesystems built during the
/// recording stay usable; their later calls are not recorded.
#[pyfunction]
pub(crate) fn record_stop(py: Python<'_>) -> PyResult<Vec<(String, u64)>> {
    raise(py, py.detach(stop))
}

/// Whether a recording is active in this process.
#[pyfunction]
pub(crate) fn record_active() -> bool {
    ACTIVE
        .lock()
        .as_ref()
        .is_some_and(|a| a.generation == fork_generation())
}
