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
//! path ending in `.gz` is written gzip-compressed, streaming, with our own
//! `fsfast-deflate` (no C library enters the wheel).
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
    // Boxed: the encoder (window and hash tables) is far larger than a
    // buffered file.
    Gzip(Box<GzipWriter<BufWriter<File>>>),
}

/// A gzip member written piece by piece to `inner` (RFC 1952; level 6,
/// MTIME 0, so the same trace gives the same bytes).
struct GzipWriter<W: Write> {
    encoder: fsfast_deflate::gzip::GzipEncoder,
    inner: W,
    /// Compressed bytes on their way to `inner`; kept for its capacity.
    packed: Vec<u8>,
}

impl<W: Write> GzipWriter<W> {
    fn new(inner: W) -> Self {
        Self {
            encoder: fsfast_deflate::gzip::GzipEncoder::new(fsfast_deflate::Level::DEFAULT),
            inner,
            packed: Vec::new(),
        }
    }

    fn encode(&mut self, input: &[u8], flush: fsfast_deflate::Flush) -> std::io::Result<()> {
        self.packed.clear();
        self.encoder
            .write(input, &mut self.packed, flush)
            .map_err(std::io::Error::other)?;
        self.inner.write_all(&self.packed)
    }

    /// Ends the member (CRC32 and ISIZE) and flushes `inner`.
    fn finish(mut self) -> std::io::Result<W> {
        self.encode(&[], fsfast_deflate::Flush::Finish)?;
        self.inner.flush()?;
        Ok(self.inner)
    }
}

impl<W: Write> Write for GzipWriter<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.encode(buf, fsfast_deflate::Flush::None)?;
        Ok(buf.len())
    }

    /// A sync flush: what is in `inner` afterwards decodes to everything
    /// written so far, so a trace cut off by a crash is readable up to its
    /// last flush.
    fn flush(&mut self) -> std::io::Result<()> {
        self.encode(&[], fsfast_deflate::Flush::Sync)?;
        self.inner.flush()
    }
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
                Some(Out::Gzip(w)) => w.finish().map(drop),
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
            Out::Gzip(Box::new(GzipWriter::new(buffered)))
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

#[cfg(test)]
mod tests {
    use super::*;
    use fsfast_deflate::Status;
    use fsfast_deflate::gzip::GzipDecoder;

    fn lines(n: usize) -> Vec<u8> {
        (0..n)
            .flat_map(|i| {
                format!("{{\"t\":\"read\",\"off\":{},\"len\":4096}}\n", i * 4096).into_bytes()
            })
            .collect()
    }

    // spec: none
    // What `fsfast.tuning.record` promises for a `.gz` path (ADR-0004 §8):
    // after a flush the file decodes to everything written so far, and the
    // closed file is one complete gzip member. The independent reader is
    // CPython's gzip in tests/python/test_a0b_closeout.py.
    #[test]
    fn a_flushed_trace_is_readable_and_a_finished_one_is_a_whole_member() {
        let data = lines(5000);
        let mut w = GzipWriter::new(Vec::new());
        let mut written = 0;
        for piece in data.chunks(7919) {
            w.write_all(piece).unwrap();
            written += piece.len();
            w.flush().unwrap();
            let mut d = GzipDecoder::new();
            let mut out = Vec::new();
            let (used, status) = d.read(&w.inner, &mut out, usize::MAX).unwrap();
            assert_eq!(used, w.inner.len());
            assert_ne!(status, Status::Done, "the member is still open");
            assert_eq!(out, data[..written]);
        }
        let file = w.finish().unwrap();
        assert!(
            file.len() < data.len() / 4,
            "{} of {}",
            file.len(),
            data.len()
        );
        assert_eq!(
            fsfast_deflate::gzip::decompress(&file, usize::MAX).unwrap(),
            data
        );
        // MTIME 0: the bytes do not depend on when the trace was written.
        assert_eq!(&file[4..8], &[0, 0, 0, 0]);
    }

    // spec: none
    // `Write::write` reports the whole buffer as taken, also when the
    // encoder has no output for it yet (std's contract for `write_all`).
    #[test]
    fn an_empty_trace_is_a_valid_member() {
        let mut w = GzipWriter::new(Vec::new());
        assert_eq!(w.write(b"").unwrap(), 0);
        let file = w.finish().unwrap();
        assert_eq!(fsfast_deflate::gzip::decompress(&file, 16).unwrap(), b"");
    }
}
