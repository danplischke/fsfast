//! `RustFileSystem`: the Python-facing wrapper around a backend.
//!
//! Every operation exists twice: a sync method that releases the
//! interpreter and blocks on the Rust future (no event loop, no thread hop),
//! and an `*_async` method returning an asyncio awaitable. Both run the same
//! future from [`crate::ops`].

use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;

use fsfast_core::{Error, Result};
use fsfast_engine::tune::bounds::KnobBounds;
use fsfast_engine::tune::options::Mode;
use fsfast_engine::tune::pins::{Knob, KnobSource, KnobState};
use fsfast_engine::tune::registry::HostSnapshot;
use fsfast_engine::tune::signals::keys;
use fsfast_engine::{OpKind, PriceClass, SizeBucket, StatsSnapshot};
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict, PyList, PyTuple};

use crate::convert::{bytes_from_py, options_from_py, options_to_py, zeroed_bytes};
use crate::errors::to_pyerr;
use crate::knobs::{ReadKnobs, WriteKnobs};
use crate::ops::{self, FsInner, OnError, OpenReadOptions, write_mode};
use crate::out::{Converted, PyOut, convert};
use crate::runtime::{block_on, block_on_inline, runtime, spawn_async};

/// A Rust filesystem backend (local, memory, ...) created by
/// `make_filesystem(protocol, options)`.
///
/// Paths are protocol-stripped fsspec paths. Batch methods take
/// `on_error="raise"` (raise the first failure in input order) or
/// `"return"` (an exception instance in place of each failed item) and run
/// at most `batch_size` items at a time (default: the backend's preferred
/// concurrency; `-1` for no limit).
#[pyclass(frozen, module = "fsfast._core")]
pub struct RustFileSystem {
    inner: Arc<FsInner>,
}

/// `__reduce__` result: `(make_filesystem, (protocol, options))`.
type Reduced<'py> = (Bound<'py, PyAny>, (String, Bound<'py, PyDict>));

fn raise<T>(py: Python<'_>, r: Result<T>) -> PyResult<T> {
    r.map_err(|e| to_pyerr(py, &e))
}

fn on_error(py: Python<'_>, s: &str) -> PyResult<OnError> {
    raise(py, OnError::parse(s))
}

fn mode(py: Python<'_>, s: &str) -> PyResult<fsfast_core::WriteMode> {
    raise(py, write_mode(s))
}

fn datas_from_py(items: &[Bound<'_, PyAny>]) -> PyResult<Vec<bytes::Bytes>> {
    items.iter().map(bytes_from_py).collect()
}

impl RustFileSystem {
    pub(crate) fn create(protocol: &str, options: fsfast_core::Options) -> Result<Self> {
        Ok(RustFileSystem {
            inner: Arc::new(FsInner::new(protocol, options)?),
        })
    }

    fn fs(&self) -> Arc<FsInner> {
        self.inner.clone()
    }

    /// Run a batch future synchronously and convert its result. Its items
    /// run concurrently, so their blocking steps go to the blocking pool
    /// (inline they would run one after another).
    fn sync<'py, F>(&self, py: Python<'py>, fut: F) -> PyResult<Bound<'py, PyAny>>
    where
        F: Future<Output = Result<PyOut>> + Send,
    {
        let out = block_on(py, fut)?;
        convert(py, out, self.inner.backend)
    }

    /// Run one operation synchronously and convert its result. The calling
    /// thread waits for it anyway, so the backend may run its short blocking
    /// steps (a `stat`, a small read or write) inline on this thread instead
    /// of paying a blocking-pool round trip (`fsfast_core::blocking`).
    fn sync_one<'py, F>(&self, py: Python<'py>, fut: F) -> PyResult<Bound<'py, PyAny>>
    where
        F: Future<Output = Result<PyOut>> + Send,
    {
        let out = block_on_inline(py, fut)?;
        convert(py, out, self.inner.backend)
    }

    /// Return an asyncio awaitable for `fut` (see
    /// [`crate::runtime::spawn_async`]): polled once on the calling thread
    /// (an already-resolved future when that completes it), then resolved
    /// through the event loop's completion queue.
    ///
    /// Without a running event loop this raises `RuntimeError` *before*
    /// polling, so a call that fails has no side effects.
    fn spawn<'py, F>(&self, py: Python<'py>, fut: F) -> PyResult<Bound<'py, PyAny>>
    where
        F: Future<Output = Result<PyOut>> + Send + 'static,
    {
        let backend = self.inner.backend;
        spawn_async(
            py,
            Box::pin(async move {
                Converted {
                    out: fut.await,
                    backend,
                }
            }),
        )
    }
}

#[pymethods]
impl RustFileSystem {
    /// Canonical protocol name of the backend.
    #[getter]
    fn protocol(&self) -> &'static str {
        self.inner.backend.name()
    }

    /// Every protocol name the backend serves.
    #[getter]
    fn protocols<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        PyTuple::new(py, self.inner.backend.protocols)
    }

    /// The options the backend was built from.
    #[getter]
    fn options<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        options_to_py(py, &self.inner.options)
    }

    /// Backend capabilities as a dict of booleans.
    fn capabilities<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let c = raise(py, self.inner.fs())?.capabilities();
        let d = PyDict::new(py);
        d.set_item("hierarchical", c.hierarchical)?;
        d.set_item("atomic_rename", c.atomic_rename)?;
        d.set_item("server_side_copy", c.server_side_copy)?;
        d.set_item("append", c.append)?;
        d.set_item("conditional_create", c.conditional_create)?;
        d.set_item("random_write", c.random_write)?;
        d.set_item("versioning", c.versioning)?;
        d.set_item("signed_urls", c.signed_urls)?;
        d.set_item("pinned_reads", c.pinned_reads)?;
        Ok(d)
    }

    /// Backend I/O hints (`request_size`, `max_concurrency`,
    /// `coalesce_gap`, `max_coalesced`).
    fn io_hints<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let h = raise(py, self.inner.fs())?.io_hints();
        let d = PyDict::new(py);
        d.set_item("request_size", h.request_size)?;
        d.set_item("max_concurrency", h.max_concurrency)?;
        d.set_item("coalesce_gap", h.coalesce_gap)?;
        d.set_item("max_coalesced", h.max_coalesced)?;
        Ok(d)
    }

    // ---- metadata ---------------------------------------------------------

    /// fsspec `info(path)` dict.
    fn info<'py>(&self, py: Python<'py>, path: String) -> PyResult<Bound<'py, PyAny>> {
        self.sync_one(py, ops::info(self.fs(), path))
    }

    /// Awaitable `info(path)`.
    fn info_async<'py>(&self, py: Python<'py>, path: String) -> PyResult<Bound<'py, PyAny>> {
        self.spawn(py, ops::info(self.fs(), path))
    }

    /// `(modified, created)` timestamps of `path` as timezone-aware UTC
    /// datetimes (`None` where the backend does not know them).
    fn times<'py>(&self, py: Python<'py>, path: String) -> PyResult<Bound<'py, PyAny>> {
        self.sync_one(py, ops::times(self.fs(), path))
    }

    /// Awaitable `times`.
    fn times_async<'py>(&self, py: Python<'py>, path: String) -> PyResult<Bound<'py, PyAny>> {
        self.spawn(py, ops::times(self.fs(), path))
    }

    /// `info` for many paths, concurrently.
    #[pyo3(signature = (paths, on_error="raise", batch_size=None))]
    fn info_many<'py>(
        &self,
        py: Python<'py>,
        paths: Vec<String>,
        on_error: &str,
        batch_size: Option<i64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let oe = self::on_error(py, on_error)?;
        self.sync(py, ops::info_many(self.fs(), paths, oe, batch_size))
    }

    /// Awaitable `info_many`.
    #[pyo3(signature = (paths, on_error="raise", batch_size=None))]
    fn info_many_async<'py>(
        &self,
        py: Python<'py>,
        paths: Vec<String>,
        on_error: &str,
        batch_size: Option<i64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let oe = self::on_error(py, on_error)?;
        self.spawn(py, ops::info_many(self.fs(), paths, oe, batch_size))
    }

    /// Directory listing: info dicts, or names when `detail=False`.
    #[pyo3(signature = (path, detail=true))]
    fn ls<'py>(&self, py: Python<'py>, path: String, detail: bool) -> PyResult<Bound<'py, PyAny>> {
        self.sync_one(py, ops::ls(self.fs(), path, detail))
    }

    /// Awaitable `ls`.
    #[pyo3(signature = (path, detail=true))]
    fn ls_async<'py>(
        &self,
        py: Python<'py>,
        path: String,
        detail: bool,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.spawn(py, ops::ls(self.fs(), path, detail))
    }

    /// Recursive listing sorted by name: `{name: info}` when `detail`, else
    /// a list of names. `as_list=True` (with `detail`) returns the list of
    /// info dicts instead, keeping entries that share a name (an object
    /// store's file `a` next to its prefix `a/`), which the dict collapses.
    #[pyo3(signature = (path, maxdepth=None, withdirs=false, detail=false, as_list=false))]
    fn find<'py>(
        &self,
        py: Python<'py>,
        path: String,
        maxdepth: Option<i64>,
        withdirs: bool,
        detail: bool,
        as_list: bool,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.sync_one(
            py,
            ops::find(self.fs(), path, maxdepth, withdirs, detail, as_list),
        )
    }

    /// Awaitable `find`.
    #[pyo3(signature = (path, maxdepth=None, withdirs=false, detail=false, as_list=false))]
    fn find_async<'py>(
        &self,
        py: Python<'py>,
        path: String,
        maxdepth: Option<i64>,
        withdirs: bool,
        detail: bool,
        as_list: bool,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.spawn(
            py,
            ops::find(self.fs(), path, maxdepth, withdirs, detail, as_list),
        )
    }

    /// Whether `path` exists.
    fn exists<'py>(&self, py: Python<'py>, path: String) -> PyResult<Bound<'py, PyAny>> {
        self.sync_one(py, ops::exists(self.fs(), path))
    }

    /// Awaitable `exists`.
    fn exists_async<'py>(&self, py: Python<'py>, path: String) -> PyResult<Bound<'py, PyAny>> {
        self.spawn(py, ops::exists(self.fs(), path))
    }

    // ---- reading ----------------------------------------------------------

    /// fsspec `cat_file(path, start, end)` (Python slice semantics; the size
    /// is looked up only for negative ranges). `seek_read` selects the
    /// semantics of fsspec's generic `cat_file` instead (seek, then
    /// `read(end - pos)`: a count of -1 reads to EOF, below -1 is a
    /// `ValueError`), as used by fsspec's `LocalFileSystem`.
    #[pyo3(signature = (path, start=None, end=None, seek_read=false))]
    fn cat_file<'py>(
        &self,
        py: Python<'py>,
        path: String,
        start: Option<i64>,
        end: Option<i64>,
        seek_read: bool,
    ) -> PyResult<Bound<'py, PyAny>> {
        let first = block_on_inline(
            py,
            ops::cat_file_start(self.fs(), path, start, end, seek_read),
        )?;
        match raise(py, first)? {
            ops::CatStart::Done(data) => convert(py, Ok(PyOut::Bytes(data)), self.inner.backend),
            ops::CatStart::Direct(d) => Ok(cat_direct(py, d)?.into_any()),
        }
    }

    /// Awaitable `cat_file`.
    #[pyo3(signature = (path, start=None, end=None, seek_read=false))]
    fn cat_file_async<'py>(
        &self,
        py: Python<'py>,
        path: String,
        start: Option<i64>,
        end: Option<i64>,
        seek_read: bool,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.spawn(py, ops::cat_file(self.fs(), path, start, end, seek_read))
    }

    /// Whole contents of many files, concurrently (list in input order).
    #[pyo3(signature = (paths, on_error="raise", batch_size=None))]
    fn cat_many<'py>(
        &self,
        py: Python<'py>,
        paths: Vec<String>,
        on_error: &str,
        batch_size: Option<i64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let oe = self::on_error(py, on_error)?;
        self.sync(py, ops::cat_many(self.fs(), paths, oe, batch_size))
    }

    /// Awaitable `cat_many`.
    #[pyo3(signature = (paths, on_error="raise", batch_size=None))]
    fn cat_many_async<'py>(
        &self,
        py: Python<'py>,
        paths: Vec<String>,
        on_error: &str,
        batch_size: Option<i64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let oe = self::on_error(py, on_error)?;
        self.spawn(py, ops::cat_many(self.fs(), paths, oe, batch_size))
    }

    /// fsspec `cat_ranges(paths, starts, ends)`: grouped by path, each
    /// file's ranges coalesced by the backend, files read concurrently.
    #[pyo3(signature = (paths, starts, ends, on_error="return", batch_size=None, seek_read=false))]
    #[allow(clippy::too_many_arguments)]
    fn cat_ranges<'py>(
        &self,
        py: Python<'py>,
        paths: Vec<String>,
        starts: Vec<Option<i64>>,
        ends: Vec<Option<i64>>,
        on_error: &str,
        batch_size: Option<i64>,
        seek_read: bool,
    ) -> PyResult<Bound<'py, PyAny>> {
        let oe = self::on_error(py, on_error)?;
        self.sync(
            py,
            ops::cat_ranges(self.fs(), paths, starts, ends, oe, batch_size, seek_read),
        )
    }

    /// Awaitable `cat_ranges`.
    #[pyo3(signature = (paths, starts, ends, on_error="return", batch_size=None, seek_read=false))]
    #[allow(clippy::too_many_arguments)]
    fn cat_ranges_async<'py>(
        &self,
        py: Python<'py>,
        paths: Vec<String>,
        starts: Vec<Option<i64>>,
        ends: Vec<Option<i64>>,
        on_error: &str,
        batch_size: Option<i64>,
        seek_read: bool,
    ) -> PyResult<Bound<'py, PyAny>> {
        let oe = self::on_error(py, on_error)?;
        self.spawn(
            py,
            ops::cat_ranges(self.fs(), paths, starts, ends, oe, batch_size, seek_read),
        )
    }

    /// Open a file for reading. `cache_type` takes fsspec's names
    /// (`readahead` default, `none`, `blockcache`, `background`, `mmap`,
    /// `bytes`, `first`, `all`); `block_size`/`max_blocks` size block caches;
    /// `request_size`/`concurrency` override the backend's I/O hints.
    ///
    /// Each of these is `None` unless the caller of `open()` gave it; the
    /// value to use otherwise (a class or filesystem default) goes in
    /// `defaults` under the same name (`max_blocks` for fsspec's
    /// `maxblocks`), so the reader can report which values were explicit
    /// (`RustReader.knobs`). The effective values are the same either way.
    #[pyo3(signature = (path, cache_type=None, block_size=None, max_blocks=None, request_size=None, concurrency=None, version=None, extra=None, *, defaults=None, known=None))]
    #[allow(clippy::too_many_arguments)]
    fn open_read<'py>(
        &self,
        py: Python<'py>,
        path: String,
        cache_type: Option<String>,
        block_size: Option<usize>,
        max_blocks: Option<usize>,
        request_size: Option<usize>,
        concurrency: Option<usize>,
        version: Option<String>,
        extra: Option<&Bound<'py, PyDict>>,
        defaults: Option<&Bound<'py, PyDict>>,
        known: Option<(u64, String, String)>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let o = OpenReadOptions {
            knobs: ReadKnobs::from_py(
                cache_type,
                block_size,
                max_blocks,
                request_size,
                concurrency,
                defaults,
            )?,
            version,
            extra: options_from_py(extra)?,
            known,
        };
        self.sync_one(py, ops::open_read(self.fs(), path, o))
    }

    /// Awaitable `open_read`.
    #[pyo3(signature = (path, cache_type=None, block_size=None, max_blocks=None, request_size=None, concurrency=None, version=None, extra=None, *, defaults=None))]
    #[allow(clippy::too_many_arguments)]
    fn open_read_async<'py>(
        &self,
        py: Python<'py>,
        path: String,
        cache_type: Option<String>,
        block_size: Option<usize>,
        max_blocks: Option<usize>,
        request_size: Option<usize>,
        concurrency: Option<usize>,
        version: Option<String>,
        extra: Option<&Bound<'py, PyDict>>,
        defaults: Option<&Bound<'py, PyDict>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let o = OpenReadOptions {
            knobs: ReadKnobs::from_py(
                cache_type,
                block_size,
                max_blocks,
                request_size,
                concurrency,
                defaults,
            )?,
            version,
            extra: options_from_py(extra)?,
            known: None,
        };
        self.spawn(py, ops::open_read(self.fs(), path, o))
    }

    // ---- writing ----------------------------------------------------------

    /// Write a whole file from a bytes-like object. `mode` is `overwrite`
    /// or `create` (fsspec) — or `wb`/`xb`/`ab`.
    #[pyo3(signature = (path, data, mode="overwrite", extra=None))]
    fn pipe_file<'py>(
        &self,
        py: Python<'py>,
        path: String,
        data: &Bound<'py, PyAny>,
        mode: &str,
        extra: Option<&Bound<'py, PyDict>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let m = self::mode(py, mode)?;
        let data = bytes_from_py(data)?;
        let extra = options_from_py(extra)?;
        self.sync_one(py, ops::pipe_file(self.fs(), path, data, m, extra))
    }

    /// Awaitable `pipe_file`.
    #[pyo3(signature = (path, data, mode="overwrite", extra=None))]
    fn pipe_file_async<'py>(
        &self,
        py: Python<'py>,
        path: String,
        data: &Bound<'py, PyAny>,
        mode: &str,
        extra: Option<&Bound<'py, PyDict>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let m = self::mode(py, mode)?;
        let data = bytes_from_py(data)?;
        let extra = options_from_py(extra)?;
        self.spawn(py, ops::pipe_file(self.fs(), path, data, m, extra))
    }

    /// `pipe_file` for many files (`paths[i]` gets `datas[i]`).
    #[pyo3(signature = (paths, datas, mode="overwrite", on_error="raise", batch_size=None))]
    fn pipe_many<'py>(
        &self,
        py: Python<'py>,
        paths: Vec<String>,
        datas: Vec<Bound<'py, PyAny>>,
        mode: &str,
        on_error: &str,
        batch_size: Option<i64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let m = self::mode(py, mode)?;
        let oe = self::on_error(py, on_error)?;
        let datas = datas_from_py(&datas)?;
        self.sync(
            py,
            ops::pipe_many(self.fs(), paths, datas, m, oe, batch_size),
        )
    }

    /// Awaitable `pipe_many`.
    #[pyo3(signature = (paths, datas, mode="overwrite", on_error="raise", batch_size=None))]
    fn pipe_many_async<'py>(
        &self,
        py: Python<'py>,
        paths: Vec<String>,
        datas: Vec<Bound<'py, PyAny>>,
        mode: &str,
        on_error: &str,
        batch_size: Option<i64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let m = self::mode(py, mode)?;
        let oe = self::on_error(py, on_error)?;
        let datas = datas_from_py(&datas)?;
        self.spawn(
            py,
            ops::pipe_many(self.fs(), paths, datas, m, oe, batch_size),
        )
    }

    /// Open a file for writing (`mode` `wb`, `xb` or `ab`). `block_size` is
    /// the backend's part size hint; `buffer_size` the write-buffer size
    /// (default: the backend's request size within 64 KiB..16 MiB).
    /// `defaults` holds the values to use for those not given by the
    /// caller (see `open_read`; reported by `RustWriter.knobs`).
    #[pyo3(signature = (path, mode="wb", block_size=None, buffer_size=None, extra=None, *, defaults=None))]
    #[allow(clippy::too_many_arguments)]
    fn open_write<'py>(
        &self,
        py: Python<'py>,
        path: String,
        mode: &str,
        block_size: Option<usize>,
        buffer_size: Option<usize>,
        extra: Option<&Bound<'py, PyDict>>,
        defaults: Option<&Bound<'py, PyDict>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let m = self::mode(py, mode)?;
        let extra = options_from_py(extra)?;
        let knobs = WriteKnobs::from_py(block_size, buffer_size, defaults)?;
        self.sync(py, ops::open_write(self.fs(), path, m, knobs, extra))
    }

    /// Awaitable `open_write`.
    #[pyo3(signature = (path, mode="wb", block_size=None, buffer_size=None, extra=None, *, defaults=None))]
    #[allow(clippy::too_many_arguments)]
    fn open_write_async<'py>(
        &self,
        py: Python<'py>,
        path: String,
        mode: &str,
        block_size: Option<usize>,
        buffer_size: Option<usize>,
        extra: Option<&Bound<'py, PyDict>>,
        defaults: Option<&Bound<'py, PyDict>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let m = self::mode(py, mode)?;
        let extra = options_from_py(extra)?;
        let knobs = WriteKnobs::from_py(block_size, buffer_size, defaults)?;
        self.spawn(py, ops::open_write(self.fs(), path, m, knobs, extra))
    }

    /// Create an empty file, or truncate (`truncate=True`) / update the
    /// timestamp of an existing one.
    #[pyo3(signature = (path, truncate=true))]
    fn touch<'py>(
        &self,
        py: Python<'py>,
        path: String,
        truncate: bool,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.sync_one(py, ops::touch(self.fs(), path, truncate))
    }

    /// Awaitable `touch`.
    #[pyo3(signature = (path, truncate=true))]
    fn touch_async<'py>(
        &self,
        py: Python<'py>,
        path: String,
        truncate: bool,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.spawn(py, ops::touch(self.fs(), path, truncate))
    }

    // ---- deleting ---------------------------------------------------------

    /// Delete one file.
    fn rm_file<'py>(&self, py: Python<'py>, path: String) -> PyResult<Bound<'py, PyAny>> {
        self.sync_one(py, ops::rm_file(self.fs(), path))
    }

    /// Awaitable `rm_file`.
    fn rm_file_async<'py>(&self, py: Python<'py>, path: String) -> PyResult<Bound<'py, PyAny>> {
        self.spawn(py, ops::rm_file(self.fs(), path))
    }

    /// Delete many files with the backend's native batch delete.
    #[pyo3(signature = (paths, on_error="raise"))]
    fn rm_files<'py>(
        &self,
        py: Python<'py>,
        paths: Vec<String>,
        on_error: &str,
    ) -> PyResult<Bound<'py, PyAny>> {
        let oe = self::on_error(py, on_error)?;
        self.sync_one(py, ops::rm_files(self.fs(), paths, oe))
    }

    /// Awaitable `rm_files`.
    #[pyo3(signature = (paths, on_error="raise"))]
    fn rm_files_async<'py>(
        &self,
        py: Python<'py>,
        paths: Vec<String>,
        on_error: &str,
    ) -> PyResult<Bound<'py, PyAny>> {
        let oe = self::on_error(py, on_error)?;
        self.spawn(py, ops::rm_files(self.fs(), paths, oe))
    }

    /// Remove an empty directory.
    fn rmdir<'py>(&self, py: Python<'py>, path: String) -> PyResult<Bound<'py, PyAny>> {
        self.sync_one(py, ops::rmdir(self.fs(), path))
    }

    /// Awaitable `rmdir`.
    fn rmdir_async<'py>(&self, py: Python<'py>, path: String) -> PyResult<Bound<'py, PyAny>> {
        self.spawn(py, ops::rmdir(self.fs(), path))
    }

    /// Remove directories one after the other in the given order (children
    /// first). `ignore_missing` treats vanished directories as removed.
    #[pyo3(signature = (paths, on_error="raise", ignore_missing=false))]
    fn rmdir_many<'py>(
        &self,
        py: Python<'py>,
        paths: Vec<String>,
        on_error: &str,
        ignore_missing: bool,
    ) -> PyResult<Bound<'py, PyAny>> {
        let oe = self::on_error(py, on_error)?;
        self.sync(py, ops::rmdir_many(self.fs(), paths, oe, ignore_missing))
    }

    /// Awaitable `rmdir_many`.
    #[pyo3(signature = (paths, on_error="raise", ignore_missing=false))]
    fn rmdir_many_async<'py>(
        &self,
        py: Python<'py>,
        paths: Vec<String>,
        on_error: &str,
        ignore_missing: bool,
    ) -> PyResult<Bound<'py, PyAny>> {
        let oe = self::on_error(py, on_error)?;
        self.spawn(py, ops::rmdir_many(self.fs(), paths, oe, ignore_missing))
    }

    // ---- directories ------------------------------------------------------

    /// fsspec `mkdir(path, create_parents)`.
    #[pyo3(signature = (path, create_parents=true))]
    fn mkdir<'py>(
        &self,
        py: Python<'py>,
        path: String,
        create_parents: bool,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.sync_one(py, ops::mkdir(self.fs(), path, create_parents))
    }

    /// Awaitable `mkdir`.
    #[pyo3(signature = (path, create_parents=true))]
    fn mkdir_async<'py>(
        &self,
        py: Python<'py>,
        path: String,
        create_parents: bool,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.spawn(py, ops::mkdir(self.fs(), path, create_parents))
    }

    /// fsspec `makedirs(path, exist_ok)`.
    #[pyo3(signature = (path, exist_ok=false))]
    fn makedirs<'py>(
        &self,
        py: Python<'py>,
        path: String,
        exist_ok: bool,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.sync_one(py, ops::makedirs(self.fs(), path, exist_ok))
    }

    /// Awaitable `makedirs`.
    #[pyo3(signature = (path, exist_ok=false))]
    fn makedirs_async<'py>(
        &self,
        py: Python<'py>,
        path: String,
        exist_ok: bool,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.spawn(py, ops::makedirs(self.fs(), path, exist_ok))
    }

    /// `makedirs` for many paths, concurrently.
    #[pyo3(signature = (paths, exist_ok=true, on_error="raise", batch_size=None))]
    fn makedirs_many<'py>(
        &self,
        py: Python<'py>,
        paths: Vec<String>,
        exist_ok: bool,
        on_error: &str,
        batch_size: Option<i64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let oe = self::on_error(py, on_error)?;
        self.sync(
            py,
            ops::makedirs_many(self.fs(), paths, exist_ok, oe, batch_size),
        )
    }

    /// Awaitable `makedirs_many`.
    #[pyo3(signature = (paths, exist_ok=true, on_error="raise", batch_size=None))]
    fn makedirs_many_async<'py>(
        &self,
        py: Python<'py>,
        paths: Vec<String>,
        exist_ok: bool,
        on_error: &str,
        batch_size: Option<i64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let oe = self::on_error(py, on_error)?;
        self.spawn(
            py,
            ops::makedirs_many(self.fs(), paths, exist_ok, oe, batch_size),
        )
    }

    // ---- copy / move ------------------------------------------------------

    /// Copy one file within the filesystem (server-side where possible).
    fn cp_file<'py>(
        &self,
        py: Python<'py>,
        src: String,
        dst: String,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.sync_one(py, ops::cp_file(self.fs(), src, dst))
    }

    /// Awaitable `cp_file`.
    fn cp_file_async<'py>(
        &self,
        py: Python<'py>,
        src: String,
        dst: String,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.spawn(py, ops::cp_file(self.fs(), src, dst))
    }

    /// `cp_file` for many pairs, concurrently.
    #[pyo3(signature = (srcs, dsts, on_error="raise", batch_size=None))]
    fn cp_files<'py>(
        &self,
        py: Python<'py>,
        srcs: Vec<String>,
        dsts: Vec<String>,
        on_error: &str,
        batch_size: Option<i64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let oe = self::on_error(py, on_error)?;
        self.sync(py, ops::cp_files(self.fs(), srcs, dsts, oe, batch_size))
    }

    /// Awaitable `cp_files`.
    #[pyo3(signature = (srcs, dsts, on_error="raise", batch_size=None))]
    fn cp_files_async<'py>(
        &self,
        py: Python<'py>,
        srcs: Vec<String>,
        dsts: Vec<String>,
        on_error: &str,
        batch_size: Option<i64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let oe = self::on_error(py, on_error)?;
        self.spawn(py, ops::cp_files(self.fs(), srcs, dsts, oe, batch_size))
    }

    /// Move one path to the exact destination (atomic rename where the
    /// backend supports it).
    fn mv_file<'py>(
        &self,
        py: Python<'py>,
        src: String,
        dst: String,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.sync_one(py, ops::mv_file(self.fs(), src, dst))
    }

    /// Awaitable `mv_file`.
    fn mv_file_async<'py>(
        &self,
        py: Python<'py>,
        src: String,
        dst: String,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.spawn(py, ops::mv_file(self.fs(), src, dst))
    }

    /// `mv_file` for many pairs, concurrently.
    #[pyo3(signature = (srcs, dsts, on_error="raise", batch_size=None))]
    fn mv_files<'py>(
        &self,
        py: Python<'py>,
        srcs: Vec<String>,
        dsts: Vec<String>,
        on_error: &str,
        batch_size: Option<i64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let oe = self::on_error(py, on_error)?;
        self.sync(py, ops::mv_files(self.fs(), srcs, dsts, oe, batch_size))
    }

    /// Awaitable `mv_files`.
    #[pyo3(signature = (srcs, dsts, on_error="raise", batch_size=None))]
    fn mv_files_async<'py>(
        &self,
        py: Python<'py>,
        srcs: Vec<String>,
        dsts: Vec<String>,
        on_error: &str,
        batch_size: Option<i64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let oe = self::on_error(py, on_error)?;
        self.spawn(py, ops::mv_files(self.fs(), srcs, dsts, oe, batch_size))
    }

    // ---- local transfers --------------------------------------------------

    /// Upload a local file (a local directory becomes a directory).
    #[pyo3(signature = (lpath, rpath, mode="overwrite"))]
    fn put_file<'py>(
        &self,
        py: Python<'py>,
        lpath: PathBuf,
        rpath: String,
        mode: &str,
    ) -> PyResult<Bound<'py, PyAny>> {
        let m = self::mode(py, mode)?;
        self.sync_one(py, ops::put_file(self.fs(), lpath, rpath, m))
    }

    /// Awaitable `put_file`.
    #[pyo3(signature = (lpath, rpath, mode="overwrite"))]
    fn put_file_async<'py>(
        &self,
        py: Python<'py>,
        lpath: PathBuf,
        rpath: String,
        mode: &str,
    ) -> PyResult<Bound<'py, PyAny>> {
        let m = self::mode(py, mode)?;
        self.spawn(py, ops::put_file(self.fs(), lpath, rpath, m))
    }

    /// `put_file` for many pairs, concurrently.
    #[pyo3(signature = (lpaths, rpaths, mode="overwrite", on_error="raise", batch_size=None))]
    fn put_files<'py>(
        &self,
        py: Python<'py>,
        lpaths: Vec<PathBuf>,
        rpaths: Vec<String>,
        mode: &str,
        on_error: &str,
        batch_size: Option<i64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let m = self::mode(py, mode)?;
        let oe = self::on_error(py, on_error)?;
        self.sync(
            py,
            ops::put_files(self.fs(), lpaths, rpaths, m, oe, batch_size),
        )
    }

    /// Awaitable `put_files`.
    #[pyo3(signature = (lpaths, rpaths, mode="overwrite", on_error="raise", batch_size=None))]
    fn put_files_async<'py>(
        &self,
        py: Python<'py>,
        lpaths: Vec<PathBuf>,
        rpaths: Vec<String>,
        mode: &str,
        on_error: &str,
        batch_size: Option<i64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let m = self::mode(py, mode)?;
        let oe = self::on_error(py, on_error)?;
        self.spawn(
            py,
            ops::put_files(self.fs(), lpaths, rpaths, m, oe, batch_size),
        )
    }

    /// Download to a local file (a remote directory becomes a directory).
    fn get_file<'py>(
        &self,
        py: Python<'py>,
        rpath: String,
        lpath: PathBuf,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.sync_one(py, ops::get_file(self.fs(), rpath, lpath))
    }

    /// Awaitable `get_file`.
    fn get_file_async<'py>(
        &self,
        py: Python<'py>,
        rpath: String,
        lpath: PathBuf,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.spawn(py, ops::get_file(self.fs(), rpath, lpath))
    }

    /// `get_file` for many pairs, concurrently.
    #[pyo3(signature = (rpaths, lpaths, on_error="raise", batch_size=None))]
    fn get_files<'py>(
        &self,
        py: Python<'py>,
        rpaths: Vec<String>,
        lpaths: Vec<PathBuf>,
        on_error: &str,
        batch_size: Option<i64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let oe = self::on_error(py, on_error)?;
        self.sync(
            py,
            ops::get_files(self.fs(), rpaths, lpaths, oe, batch_size),
        )
    }

    /// Awaitable `get_files`.
    #[pyo3(signature = (rpaths, lpaths, on_error="raise", batch_size=None))]
    fn get_files_async<'py>(
        &self,
        py: Python<'py>,
        rpaths: Vec<String>,
        lpaths: Vec<PathBuf>,
        on_error: &str,
        batch_size: Option<i64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let oe = self::on_error(py, on_error)?;
        self.spawn(
            py,
            ops::get_files(self.fs(), rpaths, lpaths, oe, batch_size),
        )
    }

    // ---- misc -------------------------------------------------------------

    /// Pre-signed URL valid for `expiration` seconds.
    #[pyo3(signature = (path, expiration=100.0))]
    fn sign<'py>(
        &self,
        py: Python<'py>,
        path: String,
        expiration: f64,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.sync_one(py, ops::sign(self.fs(), path, expiration))
    }

    /// Awaitable `sign`.
    #[pyo3(signature = (path, expiration=100.0))]
    fn sign_async<'py>(
        &self,
        py: Python<'py>,
        path: String,
        expiration: f64,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.spawn(py, ops::sign(self.fs(), path, expiration))
    }

    /// Drop cached listings/metadata for `path` (and parents), or all.
    #[pyo3(signature = (path=None))]
    fn invalidate_cache(&self, py: Python<'_>, path: Option<&str>) -> PyResult<()> {
        let fs = raise(py, self.inner.fs())?;
        // Backend caches have locks: run inside the fork gate, detached so
        // that waiting for a pending fork is allowed.
        py.detach(|| {
            let _gate = crate::gate::enter();
            fs.invalidate_cache(path);
        });
        Ok(())
    }

    /// Call a backend-specific method with keyword arguments (s3fs
    /// `get_tags`, gcsfs `merge`, SMB `connect`, ...; see the backend's
    /// Python class). Unknown methods raise `NotImplementedError`.
    #[pyo3(signature = (method, args=None))]
    fn call<'py>(
        &self,
        py: Python<'py>,
        method: String,
        args: Option<&Bound<'py, PyDict>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let args = options_from_py(args)?;
        self.sync_one(py, ops::call(self.fs(), method, args))
    }

    /// Awaitable `call`.
    #[pyo3(signature = (method, args=None))]
    fn call_async<'py>(
        &self,
        py: Python<'py>,
        method: String,
        args: Option<&Bound<'py, PyDict>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let args = options_from_py(args)?;
        self.spawn(py, ops::call(self.fs(), method, args))
    }

    /// Release pooled connections (the filesystem stays usable).
    fn close<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.sync_one(py, ops::close(self.fs()))
    }

    /// Awaitable `close`.
    fn close_async<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.spawn(py, ops::close(self.fs()))
    }

    /// Request counters and latency quantiles of this instance:
    /// `{"requests", "errors", "bytes_read", "bytes_written", "retries",
    /// "throttles", "ops": {kind: {"count", "mean_us", "p50_us", "p90_us",
    /// "p99_us", "max_us"}}, "source", "calls"}`.
    ///
    /// For network backends the top-level counters and `ops` are the
    /// backend's **wire requests** (each HTTP request, SMB/SFTP message and
    /// retry attempt counts; `source` is `"wire"`), so a 256 MiB `cat_file`
    /// made of 32 ranged GETs counts 32. In-process backends (local,
    /// memory) have no wire: their counters are the calls into the
    /// backend (`source` `"calls"`). `calls` always holds the per-call
    /// counters of this instance (one per backend call made by the
    /// bindings: a batch counts one per item).
    ///
    /// Signals for the autotuner (PLAN §4.9 "Observability", ADR-0004 §7;
    /// read-only, nothing changes a value): `ops[kind]` also has `bytes`,
    /// `ttfb_p50_us`, `ttfb_p99_us`; `requests_by_class` (`get`/`put`/
    /// `free`), `app_limited`, `size_buckets[kind][bucket]` (`count`,
    /// `ttfb_p50_us`, `rate_p50_bps`), `endpoints` (HTTP host limiters:
    /// `key`, `http_version`, `limit`, `in_flight`, `available`, `owner`),
    /// `budget`, `readahead`, `coalescing` (with `amplification`), `sftp` and
    /// `smb` (`None` for other backends), and `tuner` (`mode` `"off"`, the
    /// knobs with `value`/`default`/`source`/`lo`/`hi`, and per-open sources
    /// under `opens`).
    fn stats<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let calls = stats_dict(py, &self.inner.stats.snapshot())?;
        let d = match self.inner.wire_stats() {
            Some(w) => {
                let d = stats_dict(py, &w.snapshot())?;
                d.set_item("source", "wire")?;
                d
            }
            None => {
                let d = stats_dict(py, &self.inner.stats.snapshot())?;
                d.set_item("source", "calls")?;
                d
            }
        };
        d.set_item("calls", calls)?;
        add_signals(py, &d, &self.inner)?;
        Ok(d)
    }

    /// The online tuner's retained decisions (up to 256 per host, oldest
    /// first) as a list of dicts: `host`, `seq`, `at_us` (microseconds
    /// since the host's tuner was created), `knob`, `from`, `to`, `reason`,
    /// `stat`, `log_ratio`, `seed` and the `estimators` at the time. Empty
    /// without a tuner. Rate values are milli-requests per second.
    fn tuner_decisions<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let out = PyList::empty(py);
        let snap = self.inner.tune().and_then(|t| t.endpoints());
        for h in snap.iter().flat_map(|s| s.hosts.iter()) {
            for d in &h.decisions {
                out.append(decision_dict(py, &h.key, d)?)?;
            }
        }
        Ok(out)
    }

    /// Record the part size `open(mode="wb")` uploads in when the caller
    /// gives no `block_size`: the default the Python class forwards per open
    /// (S3's `default_block_size`). Reported as
    /// `stats()["tuner"]["knobs"]["open_part_size"]` with `value`, `default`
    /// (the class default; `value` when omitted) and source `user-pinned`
    /// when `user_pinned` (a value the user gave the filesystem), else
    /// `default`. `value=None` removes the entry. Report only: the size each
    /// `open_write` uses is still the one it is passed.
    #[pyo3(signature = (value, default=None, user_pinned=false))]
    fn set_open_part_size(&self, value: Option<u64>, default: Option<u64>, user_pinned: bool) {
        let state = value.map(|v| {
            let source = if user_pinned {
                KnobSource::UserPinned
            } else {
                KnobSource::Default
            };
            KnobState::fixed(v, default.unwrap_or(v), source)
        });
        *self
            .inner
            .open_part_size
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = state;
    }

    /// Zero the counters returned by `stats()` (wire and call counters).
    /// The wire counters belong to the backend instance, which fsspec's
    /// instance cache shares between equal filesystems.
    fn reset_stats(&self) {
        self.inner.stats.reset();
        if let Some(w) = self.inner.wire_stats() {
            w.reset();
        }
        self.inner.readahead.reset();
        self.inner.coalescing.reset();
        self.inner.opens.reset();
    }

    fn __repr__(&self) -> String {
        format!("<fsfast RustFileSystem {:?}>", self.inner.protocol)
    }

    /// Pickle as `make_filesystem(protocol, options)` (a fresh backend;
    /// state of an isolated memory store is not carried over).
    fn __reduce__<'py>(&self, py: Python<'py>) -> PyResult<Reduced<'py>> {
        let f = py.import("fsfast._core")?.getattr("make_filesystem")?;
        Ok((
            f,
            (
                self.inner.protocol.clone(),
                options_to_py(py, &self.inner.options)?,
            ),
        ))
    }
}

/// One counter set as the dict `stats()` returns.
fn stats_dict<'py>(py: Python<'py>, s: &StatsSnapshot) -> PyResult<Bound<'py, PyDict>> {
    let d = PyDict::new(py);
    d.set_item("requests", s.requests)?;
    d.set_item("errors", s.errors)?;
    d.set_item("bytes_read", s.bytes_read)?;
    d.set_item("bytes_written", s.bytes_written)?;
    d.set_item("retries", s.retries)?;
    d.set_item("throttles", s.throttles)?;
    let ops = PyDict::new(py);
    let us = |x: Option<std::time::Duration>| x.map(|d| d.as_secs_f64() * 1e6);
    for op in OpKind::ALL {
        let h = s.latency(op);
        if h.count == 0 {
            continue;
        }
        let e = PyDict::new(py);
        e.set_item("count", h.count)?;
        e.set_item("mean_us", us(h.mean()))?;
        e.set_item("p50_us", us(h.quantile(0.5)))?;
        e.set_item("p90_us", us(h.quantile(0.9)))?;
        e.set_item("p99_us", us(h.quantile(0.99)))?;
        e.set_item("max_us", us(h.max()))?;
        let t = s.ttfb(op);
        e.set_item(keys::OP_BYTES, s.bytes_for(op))?;
        e.set_item(keys::TTFB_P50_US, us(t.quantile(0.5)))?;
        e.set_item(keys::TTFB_P99_US, us(t.quantile(0.99)))?;
        ops.set_item(op.as_str(), e)?;
    }
    d.set_item("ops", ops)?;
    let by_class = PyDict::new(py);
    for c in PriceClass::ALL {
        by_class.set_item(c.as_str(), s.requests_by_class(c))?;
    }
    d.set_item(keys::REQUESTS_BY_CLASS, by_class)?;
    d.set_item(keys::APP_LIMITED, s.app_limited)?;
    let sized = PyDict::new(py);
    for op in OpKind::ALL {
        let per = PyDict::new(py);
        for b in SizeBucket::ALL {
            let Some(bs) = s.size_bucket(op, b) else {
                continue;
            };
            if bs.count == 0 {
                continue;
            }
            let e = PyDict::new(py);
            e.set_item("count", bs.count)?;
            e.set_item("ttfb_p50_us", us(bs.ttfb.quantile(0.5)))?;
            e.set_item("rate_p50_bps", bs.rate_p50_bps())?;
            per.set_item(b.as_str(), e)?;
        }
        if !per.is_empty() {
            sized.set_item(op.as_str(), per)?;
        }
    }
    d.set_item(keys::SIZE_BUCKETS, sized)?;
    Ok(d)
}

/// One `stats()["tuner"]["knobs"]` entry.
fn knob_entry<'py>(
    py: Python<'py>,
    value: u64,
    default: u64,
    source: KnobSource,
    lo: u64,
    hi: u64,
) -> PyResult<Bound<'py, PyDict>> {
    let e = PyDict::new(py);
    e.set_item("value", value)?;
    e.set_item("default", default)?;
    e.set_item("source", source.as_str())?;
    e.set_item("lo", lo)?;
    e.set_item("hi", hi)?;
    e.set_item("last_change", py.None())?;
    e.set_item("reason", py.None())?;
    Ok(e)
}

/// One `stats()["tuner"]["endpoints"][host]` entry.
fn endpoint_tuner<'py>(
    py: Python<'py>,
    t: &fsfast_engine::tune::core::TunerSnapshot,
    last_changes: &std::collections::BTreeMap<Knob, fsfast_engine::tune::decision::Decision>,
) -> PyResult<Bound<'py, PyDict>> {
    let e = PyDict::new(py);
    e.set_item("state", t.state)?;
    e.set_item("seed", t.seed)?;
    let est = PyDict::new(py);
    est.set_item("btlbw_bps", t.estimators.btlbw)?;
    est.set_item("min_rtt_us", t.estimators.rtprop.map(|s| s * 1e6))?;
    est.set_item("r1_bps", t.estimators.r1)?;
    est.set_item("error_rate", t.estimators.error_rate)?;
    est.set_item("app_limited_fraction", t.estimators.app_limited_fraction)?;
    e.set_item("estimators", est)?;
    let gov = PyDict::new(py);
    gov.set_item("rate_rps", t.governor.rate)?;
    gov.set_item("cuts", t.governor.cuts)?;
    e.set_item("governor", gov)?;
    let c = &t.counters;
    let counters = PyDict::new(py);
    counters.set_item("decisions", c.decisions)?;
    counters.set_item("probes", c.probes)?;
    counters.set_item("probe_requests", c.probe_requests)?;
    counters.set_item("reverts", c.reverts)?;
    counters.set_item("freezes", c.freezes)?;
    counters.set_item("fallbacks", c.fallbacks)?;
    counters.set_item("control_rounds", c.control_rounds)?;
    counters.set_item("requests", c.requests)?;
    counters.set_item("default_plan_requests", c.default_plan_requests)?;
    counters.set_item("r_max", c.r_max)?;
    counters.set_item("throttles", c.throttles)?;
    e.set_item("counters", counters)?;
    let last = |k: Knob| last_changes.get(&k);
    let knobs = PyDict::new(py);
    for (k, st) in &t.knobs {
        let ent = knob_entry(py, st.value, st.default, st.source, st.lo, st.hi)?;
        if let Some(d) = last(*k) {
            ent.set_item("last_change", d.at.0)?;
            ent.set_item("reason", d.reason.as_str())?;
        }
        knobs.set_item(k.name(), ent)?;
    }
    // The governor's rate: milli-requests per second, 0 = unlimited.
    let rate = t.governor.rate.map_or(0, |r| (r * 1000.0).round() as u64);
    let src = if t.governor.cuts > 0 {
        KnobSource::Online
    } else {
        KnobSource::Default
    };
    let ent = knob_entry(py, rate, 0, src, 0, 0)?;
    ent.set_item("hi", py.None())?;
    if let Some(d) = last(Knob::RequestRate) {
        ent.set_item("last_change", d.at.0)?;
        ent.set_item("reason", d.reason.as_str())?;
    }
    knobs.set_item(Knob::RequestRate.name(), ent)?;
    e.set_item("knobs", knobs)?;
    Ok(e)
}

/// One decision as the dict `tuner_decisions()` returns.
fn decision_dict<'py>(
    py: Python<'py>,
    host: &str,
    d: &fsfast_engine::tune::decision::Decision,
) -> PyResult<Bound<'py, PyDict>> {
    let e = PyDict::new(py);
    e.set_item("host", host)?;
    e.set_item("seq", d.seq)?;
    e.set_item("at_us", d.at.0)?;
    e.set_item("knob", d.knob.name())?;
    e.set_item("from", d.from)?;
    e.set_item("to", d.to)?;
    e.set_item("reason", d.reason.as_str())?;
    e.set_item("stat", d.stat)?;
    e.set_item("log_ratio", d.log_ratio)?;
    e.set_item("seed", d.seed)?;
    let est = PyDict::new(py);
    est.set_item("btlbw_bps", d.est.btlbw)?;
    est.set_item("min_rtt_us", d.est.rtprop.map(|s| s * 1e6))?;
    est.set_item("r1_bps", d.est.r1)?;
    est.set_item("error_rate", d.est.error_rate)?;
    est.set_item("app_limited_fraction", d.est.app_limited_fraction)?;
    e.set_item("estimators", est)?;
    Ok(e)
}

/// The hidden signals and the tuner section of `stats()` (PLAN §4.9
/// "Observability", ADR-0004 step 7). Read-only: nothing here changes a
/// knob.
fn add_signals<'py>(py: Python<'py>, d: &Bound<'py, PyDict>, fs: &ops::FsInner) -> PyResult<()> {
    let tune = fs.tune();
    // Endpoints (HTTP backends): the host limiters of the client's registry.
    let endpoints = PyList::empty(py);
    let mut registry_owner = None;
    let reg_snap = tune.as_ref().and_then(|t| t.endpoints());
    if let Some(snap) = &reg_snap {
        registry_owner = Some(snap.owner);
        for h in &snap.hosts {
            let e = PyDict::new(py);
            e.set_item("key", &h.key)?;
            e.set_item("http_version", h.http_version.as_str())?;
            e.set_item("limit", h.limit)?;
            e.set_item("in_flight", h.in_flight)?;
            e.set_item("available", h.available)?;
            e.set_item("in_slow_start", h.in_slow_start)?;
            e.set_item("slow_start_threshold", h.slow_start_threshold)?;
            e.set_item("owner", snap.owner)?;
            endpoints.append(e)?;
        }
    }
    d.set_item(keys::ENDPOINTS, endpoints)?;
    // Memory budget (process-wide today).
    let b = fsfast_engine::budget::MemoryBudget::global();
    let budget = PyDict::new(py);
    budget.set_item("capacity", b.capacity())?;
    budget.set_item("in_use", b.in_use())?;
    budget.set_item("available", b.available())?;
    budget.set_item("overcommitted", b.is_overcommitted())?;
    budget.set_item("peak_in_use", b.peak_in_use())?;
    budget.set_item("scope", "process")?;
    d.set_item(keys::BUDGET, budget)?;
    // Readahead of this instance's readers.
    let r = fs.readahead.snapshot();
    let ra = PyDict::new(py);
    ra.set_item("files", r.files)?;
    ra.set_item("hits", r.hits)?;
    ra.set_item("misses", r.misses)?;
    ra.set_item("resets", r.resets)?;
    ra.set_item("window_bytes_max", r.window_bytes_max)?;
    ra.set_item("bytes_prefetched", r.bytes_prefetched)?;
    ra.set_item("bytes_wasted", r.bytes_wasted)?;
    d.set_item(keys::READAHEAD, ra)?;
    // Coalescing of cat_ranges.
    let c = fs.coalescing.snapshot();
    let co = PyDict::new(py);
    co.set_item("calls", c.calls)?;
    co.set_item("ranges", c.ranges)?;
    co.set_item("groups", c.groups)?;
    co.set_item("bytes_requested", c.bytes_requested)?;
    co.set_item("bytes_fetched", c.bytes_fetched)?;
    co.set_item("amplification", c.amplification())?;
    d.set_item(keys::COALESCING, co)?;
    // Protocol signals (None for other backends).
    match tune.as_ref().and_then(|t| t.sftp()) {
        Some(w) => {
            let e = PyDict::new(py);
            e.set_item("window_max", w.window_max)?;
            e.set_item("window_last", w.window_last)?;
            e.set_item("inflight_max", w.inflight_max)?;
            d.set_item(keys::SFTP, e)?;
        }
        None => d.set_item(keys::SFTP, py.None())?,
    }
    match tune.as_ref().and_then(|t| t.smb()) {
        Some(c) => {
            let e = PyDict::new(py);
            e.set_item("credits_available", c.credits_available)?;
            e.set_item("credits_outstanding", c.credits_outstanding)?;
            e.set_item("credit_waits", c.credit_waits)?;
            d.set_item(keys::SMB, e)?;
        }
        None => d.set_item(keys::SMB, py.None())?,
    }
    // Tuner: options and knobs with their sources and bounds. No tuner is
    // attached unless the mode is online; the online tuner's endpoints follow.
    let report = tune.as_ref().map(|t| t.knobs()).unwrap_or_default();
    let at = &fs.autotune;
    let tuner = PyDict::new(py);
    tuner.set_item("mode", at.mode_str())?;
    tuner.set_item("kill_switch", at.kill_switch)?;
    if at.objective_set {
        tuner.set_item("objective", at.objective_name())?;
    } else {
        tuner.set_item("objective", py.None())?;
    }
    tuner.set_item("value_of_time", at.objective.value_of_time)?;
    tuner.set_item("egress_billed", at.objective.egress_billed)?;
    tuner.set_item("slack", at.objective.slack)?;
    // The seed of the tuner (set below once a host has one).
    tuner.set_item("seed", py.None())?;
    let bounds = PyDict::new(py);
    for (k, (lo, hi)) in &at.bounds {
        bounds.set_item(k.name(), PyList::new(py, [*lo, *hi])?)?;
    }
    tuner.set_item("bounds", bounds)?;
    // The online tuner's per-host state (A1a-5): empty unless the mode runs
    // the loops and a host has been used.
    let tuned: Vec<&HostSnapshot> = reg_snap
        .iter()
        .flat_map(|s| s.hosts.iter())
        .filter(|h| h.tuner.is_some())
        .collect();
    let loops = PyList::empty(py);
    // Only a backend that attached tuners runs loops (memory, local, smb
    // and sftp accept the options and drop them).
    if at.mode == Mode::Online && !at.kill_switch && tune.is_some() {
        for l in ["throttle_governor", "endpoint_limiter", "readahead_max"] {
            loops.append(l)?;
        }
    }
    tuner.set_item("loops", loops)?;
    let eps = PyDict::new(py);
    for h in &tuned {
        if let Some(t) = &h.tuner {
            eps.set_item(&h.key, endpoint_tuner(py, t, &h.last_changes)?)?;
        }
    }
    tuner.set_item("endpoints", eps)?;
    if let Some(t) = tuned.first().and_then(|h| h.tuner.as_ref()) {
        tuner.set_item("seed", t.seed)?;
    }
    tuner.set_item(
        "concurrency_pins",
        report
            .concurrency_pins
            .unwrap_or(fsfast_engine::tune::pins::DEFAULT_CONCURRENCY_PINS)
            .as_str(),
    )?;
    tuner.set_item("registry", registry_owner)?;
    // `lo`/`hi` of a knob: unchanged from the backend's report while the
    // tuner is off; with autotune on (or the kill switch, or explicit
    // bounds) the resolved bounds of PLAN safety rules 1 and 2.
    // User bounds are applied for `readahead_max` only (published at
    // construction) and only with the tuner on; every other knob ignores
    // them until a tuner enforces them (A1a-5), so the report never shows a
    // value outside its own range.
    let bounds_of = |k: Knob, st: &KnobState| -> (u64, u64) {
        let applied = at.mode == Mode::Online
            && !at.kill_switch
            && matches!(k, Knob::ReadaheadMax | Knob::EndpointConcurrency);
        let explicit = if applied {
            at.bounds.get(&k).copied()
        } else {
            None
        };
        if at.mode == Mode::Off && !at.kill_switch && explicit.is_none() {
            return (st.lo, st.hi);
        }
        let b = KnobBounds::resolve(k, st.value, st.source, explicit, at.kill_switch);
        (b.lo, b.hi)
    };
    let knobs = PyDict::new(py);
    for (k, st) in &report.knobs {
        let (lo, hi) = if *k == Knob::EndpointConcurrency {
            bounds_of(*k, st)
        } else {
            (st.lo, st.hi)
        };
        // A user bound on the concurrency applies to every endpoint, so the
        // reported ceiling follows it.
        let value = if *k == Knob::EndpointConcurrency && at.mode == Mode::Online && !at.kill_switch
        {
            at.bounds
                .get(k)
                .map_or(st.value, |(l, h)| st.value.clamp(*l, *h))
        } else {
            st.value
        };
        knobs.set_item(
            k.name(),
            knob_entry(py, value, st.default, st.source, lo, hi)?,
        )?;
    }
    // The readahead maximum of this instance's readers: 8 x the request
    // size within [1 MiB, 128 MiB] unless the tuner published another value
    // (A1a-5) or a reader pins it with `max_readahead`.
    let request_size = report
        .knobs
        .get(&Knob::RequestSize)
        .map(|s| s.value)
        .or_else(|| fs.fs().ok().map(|f| f.io_hints().request_size as u64));
    if let Some(rs) = request_size {
        let default = crate::ops::readahead_default(rs);
        let value = fs.live.readahead_max().unwrap_or(default);
        let pinned = at.mode == Mode::Online
            && at
                .bounds
                .get(&Knob::ReadaheadMax)
                .is_some_and(|(lo, hi)| lo == hi);
        let source = if pinned && !at.kill_switch {
            KnobSource::UserPinned
        } else {
            KnobSource::Default
        };
        let st = KnobState {
            value,
            default,
            source,
            lo: value,
            hi: value,
        };
        let (lo, hi) = bounds_of(Knob::ReadaheadMax, &st);
        knobs.set_item(
            Knob::ReadaheadMax.name(),
            knob_entry(py, value, default, source, lo, hi)?,
        )?;
    }
    // The per-open write default a Python class registered (S3: the class
    // `default_block_size`, which `open('wb')` uploads in, while the
    // backend's `part_size` above sizes `put`/`pipe` parts).
    let open_part = *fs.open_part_size.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(st) = open_part {
        knobs.set_item(
            Knob::OpenPartSize.name(),
            knob_entry(py, st.value, st.default, st.source, st.lo, st.hi)?,
        )?;
    }
    // Once a tuner decision changed a knob that only the default set, the
    // top-level entry says so and shows the live value (a user pin or
    // ceiling keeps its label: the tuner works inside it).
    for k in [Knob::EndpointConcurrency, Knob::ReadaheadMax] {
        let moved: Vec<u64> = tuned
            .iter()
            .filter(|h| h.last_changes.contains_key(&k))
            .filter_map(|h| h.tuner.as_ref())
            .filter_map(|t| t.knobs.get(&k))
            .map(|s| s.value)
            .collect();
        let (Some(live), Some(e)) = (moved.iter().max(), knobs.get_item(k.name())?) else {
            continue;
        };
        let e = e.cast_into::<PyDict>()?;
        let src: String = e
            .get_item("source")?
            .map(|v| v.extract())
            .transpose()?
            .unwrap_or_default();
        if src == KnobSource::Default.as_str() {
            e.set_item("value", live)?;
            e.set_item("source", KnobSource::Online.as_str())?;
        }
    }
    tuner.set_item("knobs", knobs)?;
    let opens = PyDict::new(py);
    for (k, src, n) in fs.opens.snapshot() {
        let e = match opens.get_item(k.name())? {
            Some(e) => e.cast_into::<PyDict>()?,
            None => {
                let e = PyDict::new(py);
                opens.set_item(k.name(), &e)?;
                e
            }
        };
        e.set_item(src.as_str(), n)?;
    }
    tuner.set_item("opens", opens)?;
    let (mut decisions, mut probe_requests) = (0u64, 0u64);
    for t in tuned.iter().filter_map(|h| h.tuner.as_ref()) {
        decisions += t.counters.decisions;
        probe_requests += t.counters.probe_requests;
    }
    tuner.set_item("decisions", decisions)?;
    tuner.set_item("probe_requests", probe_requests)?;
    d.set_item(keys::TUNER, tuner)?;
    Ok(())
}

/// Second phase of a large `cat_file` (see [`ops::cat_file_start`]): the
/// result is read straight into a new `bytes` object, with the interpreter
/// released; signals cancel the read as for every sync call (the object is
/// then dropped unseen).
fn cat_direct<'py>(py: Python<'py>, d: ops::DirectCat) -> PyResult<Bound<'py, PyBytes>> {
    let len = d.len;
    let (obj, mut buf) = zeroed_bytes(py, len)?;
    let dst = buf.as_mut_slice();
    let slot = runtime();
    let got = raise(py, py.detach(|| d.fill(&slot, dst))?)?;
    if got == len {
        return Ok(obj);
    }
    // The file shrank while it was read: return what there is.
    Ok(PyBytes::new(py, &buf.as_mut_slice()[..got]))
}

/// Build the Rust filesystem for `protocol` from `options` (the backend's
/// fsspec-compatible `storage_options`; unknown options are a `ValueError`).
#[pyfunction]
#[pyo3(signature = (protocol, options=None))]
pub(crate) fn make_filesystem(
    py: Python<'_>,
    protocol: &str,
    options: Option<&Bound<'_, PyDict>>,
) -> PyResult<RustFileSystem> {
    let opts = options_from_py(options)?;
    let protocol = protocol.to_owned();
    let slot = crate::runtime::runtime();
    // Building may do I/O (credential discovery, ...): release the
    // interpreter, and enter the runtime in case the backend spawns tasks.
    let r: std::result::Result<RustFileSystem, Error> = py.detach(move || {
        let _ctx = slot.handle().enter();
        RustFileSystem::create(&protocol, opts)
    });
    raise(py, r)
}
