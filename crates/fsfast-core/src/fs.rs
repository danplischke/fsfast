//! The filesystem, read-handle and write-handle traits.
//!
//! Design notes (see docs/PLAN.md §4.3):
//! * The model is **handle-based**. Stateful protocols (SMB, SFTP, local) keep
//!   an open file handle and pipeline I/O on it; object stores implement a
//!   handle as "key + version token" and issue stateless ranged GETs.
//! * Everything is async. The Python layer drives futures on a shared tokio
//!   runtime with the GIL released.
//! * Default method bodies are correct but simple. Backends override them
//!   whenever the protocol can do better (server-side copy, batch delete,
//!   compounding, native suffix ranges, ...). `fsfast-engine` provides the
//!   heavy performance machinery (readahead, parallel ranged GET, retries,
//!   adaptive concurrency) that backends compose.

use std::collections::BTreeMap;
use std::fmt;
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures::stream::BoxStream;
use futures::{StreamExt, stream};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::range::{ByteRange, RangePolicy, plan_ranges, split_range};
use crate::{Error, ErrorKind, FileInfo, Options, Result, path};

/// What a backend can do natively. The engine and the Python layer pick
/// strategies from these flags instead of hard-coding backend names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Capabilities {
    /// Real directories exist (local, SMB, SFTP, ADLS Gen2). `false` means
    /// directories are emulated from key prefixes (S3, GCS, Blob).
    pub hierarchical: bool,
    /// `mv_file` is a single atomic server operation.
    pub atomic_rename: bool,
    /// `cp_file` happens server-side without moving data through the client.
    pub server_side_copy: bool,
    /// Open mode `ab` is supported.
    pub append: bool,
    /// Open mode `xb` is atomic (create-if-not-exists enforced by the server).
    pub conditional_create: bool,
    /// Writes at arbitrary offsets are supported.
    pub random_write: bool,
    /// Object versions can be listed/read.
    pub versioning: bool,
    /// `sign()` can produce pre-signed URLs.
    pub signed_urls: bool,
    /// Reads can be pinned to the version observed at open time.
    pub pinned_reads: bool,
}

/// I/O sizing hints the engine uses for request sizing and concurrency.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IoHints {
    /// Preferred size of a single read/write request in bytes.
    pub request_size: usize,
    /// Maximum useful number of concurrent requests per handle / operation.
    pub max_concurrency: usize,
    /// Merge ranged reads whose gap is at most this many bytes.
    pub coalesce_gap: u64,
    /// Never merge ranges into a single request larger than this.
    pub max_coalesced: u64,
}

impl Default for IoHints {
    fn default() -> Self {
        IoHints {
            request_size: 8 << 20,
            max_concurrency: 16,
            coalesce_gap: 1 << 20,
            max_coalesced: 32 << 20,
        }
    }
}

/// How `open_write` treats an existing target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WriteMode {
    /// Mode `wb`: replace.
    #[default]
    Overwrite,
    /// Mode `xb`: fail with `AlreadyExists` if the target exists.
    CreateNew,
    /// Mode `ab`: append (only if `Capabilities::append`).
    Append,
}

/// Options for [`FileSystem::open_read`].
#[derive(Debug, Clone)]
pub struct ReadOptions {
    /// Hint for request size; `None` uses the backend default.
    pub block_size: Option<usize>,
    /// Read a specific version (S3 version id, GCS generation, ...).
    pub version: Option<String>,
    /// Pin all reads on the handle to the version observed at open time, so a
    /// concurrent overwrite surfaces as `PreconditionFailed` instead of mixed
    /// bytes. Default `true`; ignored when the backend cannot pin.
    pub pin_version: bool,
    /// Backend-specific extras (e.g. S3 `SSECustomerKey`).
    pub extra: Options,
    /// Metadata the caller already holds for this path: an entry of a
    /// listing, the result of [`FileSystem::info`], or the `info` of an
    /// earlier [`FileSystem::read_range`]. A backend may build the handle
    /// from it instead of asking the server again (object stores: no HEAD
    /// before the first GET).
    ///
    /// It is a hint, and it may be stale. A backend uses it only when
    /// staleness cannot go unnoticed: either the handle's reads are pinned
    /// to `known.version` (a replaced object then fails with
    /// `PreconditionFailed`, exactly as if it had been replaced right after
    /// a real open), or the handle does not depend on the size at open
    /// ([`ReadHandle::current_size`] is `Some`). Otherwise, and whenever
    /// `known` describes a directory or a different [`ReadOptions::version`],
    /// the backend ignores it and opens as usual. Ignoring it is always
    /// correct, which is what backends that do not know the field do.
    pub known: Option<FileInfo>,
}

impl Default for ReadOptions {
    fn default() -> Self {
        ReadOptions {
            block_size: None,
            version: None,
            pin_version: true,
            extra: Options::new(),
            known: None,
        }
    }
}

impl ReadOptions {
    /// These options with [`ReadOptions::known`] set.
    pub fn with_known(mut self, info: FileInfo) -> Self {
        self.known = Some(info);
        self
    }
}

/// The result of [`FileSystem::read_range`]: the bytes of a range together
/// with what the same exchange told about the file.
#[derive(Debug, Clone, PartialEq)]
pub struct RangeRead {
    /// The bytes of [`RangeRead::range`].
    pub data: Bytes,
    /// The absolute range `data` covers: the requested range resolved against
    /// the file's size (a suffix range becomes absolute, an end past EOF is
    /// clamped). `range.end - range.start == data.len()`.
    pub range: Range<u64>,
    /// Metadata of the file the bytes came from: at least its full `size`
    /// and, on backends that can pin reads, the `version` `data` belongs to.
    /// Passing it as [`ReadOptions::known`] opens a handle on the same
    /// version without another metadata request.
    pub info: FileInfo,
}

/// One page of a streamed listing ([`FileSystem::ls_pages`],
/// [`FileSystem::find_pages`]).
pub type ListPage = Vec<FileInfo>;

/// Options for [`FileSystem::open_write`] and [`FileSystem::pipe_file`].
#[derive(Debug, Clone, Default)]
pub struct WriteOptions {
    pub mode: WriteMode,
    /// Part / block size hint for multipart-style uploads.
    pub block_size: Option<usize>,
    pub content_type: Option<String>,
    /// User metadata (S3 `x-amz-meta-*`, GCS metadata, ...).
    pub metadata: BTreeMap<String, String>,
    /// Backend-specific extras (e.g. S3 `ServerSideEncryption`, `ACL`).
    pub extra: Options,
}

impl WriteOptions {
    pub fn with_mode(mut self, mode: WriteMode) -> Self {
        self.mode = mode;
        self
    }
}

/// Options for [`FileSystem::find`].
#[derive(Debug, Clone, Copy, Default)]
pub struct FindOptions {
    /// Maximum recursion depth below the root (1 = immediate children only).
    pub maxdepth: Option<usize>,
    /// Include directories in the result (fsspec `withdirs=True`); the root
    /// itself is included when it is a directory, matching fsspec.
    pub withdirs: bool,
}

/// An open file for reading.
///
/// Implementations must be safe to use concurrently: the engine issues many
/// `read_at` calls on one handle in parallel.
#[async_trait]
pub trait ReadHandle: Send + Sync + fmt::Debug {
    /// Metadata observed when the handle was opened.
    fn info(&self) -> &FileInfo;

    /// Size in bytes at open time.
    fn size(&self) -> u64 {
        self.info().size
    }

    fn io_hints(&self) -> IoHints {
        IoHints::default()
    }

    /// Read `len` bytes starting at `offset`.
    ///
    /// Must return exactly `min(len, size - offset)` bytes (empty at/after
    /// EOF). Implementations split internally if the protocol caps request
    /// sizes (e.g. SMB `MaxReadSize`). For a handle whose size is not fixed
    /// at open ([`ReadHandle::current_size`] returns `Some`), `size` is the
    /// file's current size: data appended after open is returned.
    async fn read_at(&self, offset: u64, len: usize) -> Result<Bytes>;

    /// [`ReadHandle::read_at`] into caller memory: fill `dst` with the bytes
    /// at `offset` and return how many were written, which is exactly
    /// `min(dst.len(), size - offset)` (0 at/after EOF), under the same
    /// rules as `read_at`. Bytes of `dst` past the returned count are
    /// unspecified (a backend may have used them as scratch space).
    ///
    /// This is the path for destinations that already exist: a Python
    /// `bytes`/`bytearray` being filled, a slice of a larger result buffer.
    /// The default reads with `read_at` and copies once. Backends override
    /// it to receive straight into `dst` (body chunks copied to their final
    /// place as they arrive, decryption into the destination, `pread`),
    /// which removes the intermediate buffer and its copy.
    ///
    /// On error, `dst` may be partly overwritten.
    async fn read_at_into(&self, offset: u64, dst: &mut [u8]) -> Result<usize> {
        let data = self.read_at(offset, dst.len()).await?;
        // A backend returning more than it was asked for breaks the
        // `read_at` contract; never write past what the caller offered.
        let n = data.len().min(dst.len());
        dst[..n].copy_from_slice(&data[..n]);
        Ok(n)
    }

    /// Whether [`ReadHandle::read_at_into`] is implemented natively, i.e.
    /// receives into the destination without an intermediate buffer of the
    /// whole request. `false` (the default) for the copying default.
    ///
    /// Readers use it to pick a strategy for a destination they only borrow
    /// (which cannot be handed to spawned tasks): with a native
    /// implementation they poll several `read_at_into` calls on disjoint
    /// parts of the destination from one task; without one they keep
    /// fetching owned buffers on separate tasks, where the backend's own CPU
    /// work (assembly, decryption) runs in parallel, and copy at the end.
    /// Return `true` when every `read_at_into` call fills the destination
    /// without an intermediate buffer (not when only some reads do).
    fn fills_caller_buffers(&self) -> bool {
        false
    }

    /// The file's current size, for handles whose reads are *not* pinned to
    /// the version observed at open (a local file being appended to), so
    /// that readers can follow it the way a Python file object reads to the
    /// current end of file. `None` (the default) means the size is fixed at
    /// [`ReadHandle::size`] and `read_at` never returns data past it.
    ///
    /// Readers call this only when a read reaches the size they know.
    async fn current_size(&self) -> Result<Option<u64>> {
        Ok(None)
    }

    /// Read several ranges. The default coalesces nearby ranges using
    /// [`ReadHandle::io_hints`] and fetches the merged ranges concurrently.
    /// Returned buffers correspond 1:1 to `ranges`; ranges past EOF are
    /// truncated.
    async fn read_ranges(&self, ranges: &[Range<u64>]) -> Result<Vec<Bytes>> {
        read_ranges_coalesced(self, ranges).await
    }

    /// Release server-side resources. Dropping without `close` must not leak
    /// indefinitely, but `close` lets errors surface.
    async fn close(&self) -> Result<()> {
        Ok(())
    }
}

/// An open file for writing.
///
/// Data becomes visible only after a successful [`WriteHandle::close`]
/// (object stores) or progressively (hierarchical filesystems); either way,
/// `close` must be called on success and `abort` on failure.
#[async_trait]
pub trait WriteHandle: Send + fmt::Debug {
    /// Append `data` to the stream. Backends may buffer and upload parts
    /// concurrently in the background.
    async fn write(&mut self, data: Bytes) -> Result<()>;

    /// Push buffered data to the server where the protocol allows it.
    async fn flush(&mut self) -> Result<()> {
        Ok(())
    }

    /// Finish the write and make the data visible. Idempotent after success.
    async fn close(&mut self) -> Result<()>;

    /// Discard the write and clean up partial state (abort multipart upload,
    /// delete temp file, ...).
    async fn abort(&mut self) -> Result<()>;

    /// Bytes accepted by `write` so far.
    fn bytes_written(&self) -> u64;
}

/// A filesystem backend.
///
/// Paths are fsspec-style protocol-stripped strings (see [`crate::path`]).
#[async_trait]
pub trait FileSystem: Send + Sync + fmt::Debug + 'static {
    /// Protocol names this backend serves, first is canonical (e.g. `["s3", "s3a"]`).
    fn protocols(&self) -> &'static [&'static str];

    fn capabilities(&self) -> Capabilities;

    fn io_hints(&self) -> IoHints {
        IoHints::default()
    }

    /// Metadata for one path. `NotFound` if it does not exist.
    async fn info(&self, path: &str) -> Result<FileInfo>;

    /// Immediate children of a directory. Listing a file returns `[info(file)]`
    /// (fsspec behaviour). `NotFound` if the path does not exist.
    async fn ls(&self, path: &str) -> Result<Vec<FileInfo>>;

    /// Recursive listing, sorted by name. Object stores should override with a
    /// flat (delimiter-less) listing.
    async fn find(&self, path: &str, opts: &FindOptions) -> Result<Vec<FileInfo>> {
        find_bfs(self, path, opts).await
    }

    /// [`FileSystem::ls`] as a stream of pages, for directories too large to
    /// hold as one `Vec`: memory stays bounded by the page size as long as
    /// the consumer keeps up, and the first entries are available after the
    /// first server round trip.
    ///
    /// The pages together hold exactly the entries `ls` returns; their order
    /// and sizes are the backend's (the protocol's own paging: 1000 keys on
    /// S3, one QUERY_DIRECTORY / READDIR reply on SMB / SFTP). Empty pages
    /// are allowed. An error ends the stream; pages already yielded stay
    /// valid. Errors `ls` reports up front (`NotFound`) arrive as the first
    /// item.
    ///
    /// The default yields the whole `ls` result as one page, so it is always
    /// correct and never cheaper; backends with paged listings override it.
    fn ls_pages<'a>(&'a self, path: &'a str) -> BoxStream<'a, Result<ListPage>> {
        stream::once(async move { self.ls(path).await }).boxed()
    }

    /// [`FileSystem::find`] as a stream of pages (see
    /// [`FileSystem::ls_pages`]). The pages together hold exactly the
    /// entries `find` returns. Unlike `find`, the order is not specified:
    /// sorting needs the whole result. Callers that need the sorted order
    /// use `find`.
    ///
    /// The default yields the whole `find` result as one page.
    fn find_pages<'a>(
        &'a self,
        path: &'a str,
        opts: &'a FindOptions,
    ) -> BoxStream<'a, Result<ListPage>> {
        stream::once(async move { self.find(path, opts).await }).boxed()
    }

    async fn exists(&self, path: &str) -> Result<bool> {
        match self.info(path).await {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    async fn open_read(&self, path: &str, opts: &ReadOptions) -> Result<Arc<dyn ReadHandle>>;

    async fn open_write(&self, path: &str, opts: &WriteOptions) -> Result<Box<dyn WriteHandle>>;

    /// Read a whole file or a byte range of it.
    async fn cat_file(&self, path: &str, range: ByteRange) -> Result<Bytes> {
        let h = self.open_read(path, &ReadOptions::default()).await?;
        let r = range.resolve(h.size());
        let out = if r.end > r.start {
            h.read_at(r.start, (r.end - r.start) as usize).await
        } else {
            Ok(Bytes::new())
        };
        let closed = h.close().await;
        let out = out?;
        closed?;
        Ok(out)
    }

    /// Read a byte range of a file and return, with the bytes, the file's
    /// metadata as that same exchange reported it ([`RangeRead`]).
    ///
    /// This is the primitive for "read the start, then decide": a caller
    /// that does not know the size asks for the first N bytes; if the file
    /// is larger, `info` gives the full size and the version to pin, and
    /// passing it as [`ReadOptions::known`] opens a handle for the rest
    /// without a second metadata request and without reading the first
    /// bytes again. Object stores override this with a single ranged GET
    /// (the response carries the total size and the ETag / generation).
    ///
    /// `opts.version` selects a version as in [`FileSystem::open_read`];
    /// `opts.known` may be used as described there.
    ///
    /// The default opens a handle, reads and closes, like
    /// [`FileSystem::cat_file`].
    async fn read_range(
        &self,
        path: &str,
        range: ByteRange,
        opts: &ReadOptions,
    ) -> Result<RangeRead> {
        read_range_via_handle(self, path, range, opts).await
    }

    /// Read many ranges of one file (fsspec `cat_ranges` for a single path).
    async fn cat_ranges(&self, path: &str, ranges: &[Range<u64>]) -> Result<Vec<Bytes>> {
        let h = self.open_read(path, &ReadOptions::default()).await?;
        let out = h.read_ranges(ranges).await;
        let closed = h.close().await;
        let out = out?;
        closed?;
        Ok(out)
    }

    /// Write a whole file from memory.
    async fn pipe_file(&self, path: &str, data: Bytes, opts: &WriteOptions) -> Result<()> {
        let mut w = self.open_write(path, opts).await?;
        let res = async {
            if !data.is_empty() {
                w.write(data).await?;
            }
            w.close().await
        }
        .await;
        if res.is_err() {
            let _ = w.abort().await;
        }
        res
    }

    /// Delete one file. `NotFound` if missing.
    async fn rm_file(&self, path: &str) -> Result<()>;

    /// Delete many files; one result per input path, same order.
    async fn rm_files(&self, paths: &[String]) -> Vec<Result<()>> {
        let conc = self.io_hints().max_concurrency.max(1);
        let futs: Vec<_> = paths.iter().map(|p| self.rm_file(p.as_str())).collect();
        stream::iter(futs).buffered(conc).collect().await
    }

    /// Create a directory (or bucket/container at the top level of an object
    /// store; a no-op for emulated directories below that).
    async fn mkdir(&self, path: &str, create_parents: bool) -> Result<()>;

    /// `makedirs(path, exist_ok)`.
    ///
    /// With `exist_ok`, a directory that a concurrent creator makes between
    /// the existence check and `mkdir` is success, as in fsspec (memory:
    /// `except FileExistsError: if not exist_ok: raise`; local:
    /// `os.makedirs(exist_ok=True)`). A file at `path` is still an error. If
    /// the re-check itself fails, its error is returned rather than
    /// `AlreadyExists`: nothing established that a non-directory is there
    /// (CPython's `path.isdir` swallows that error instead).
    async fn makedirs(&self, path: &str, exist_ok: bool) -> Result<()> {
        match self.info(path).await {
            Ok(i) if i.is_dir() => {
                if exist_ok {
                    Ok(())
                } else {
                    Err(Error::already_exists(path))
                }
            }
            Ok(_) => Err(Error::already_exists(path)),
            Err(e) if e.kind() == ErrorKind::NotFound => match self.mkdir(path, true).await {
                // Lost the race to a concurrent creator (F-p1-006): re-check
                // that what won is a directory before reporting success.
                Err(e) if exist_ok && e.kind() == ErrorKind::AlreadyExists => {
                    match self.info(path).await {
                        Ok(i) if i.is_dir() => Ok(()),
                        Ok(_) => Err(e),
                        Err(re) if re.kind() == ErrorKind::NotFound => Err(e),
                        Err(re) => Err(re),
                    }
                }
                r => r,
            },
            Err(e) => Err(e),
        }
    }

    /// Remove an empty directory.
    async fn rmdir(&self, path: &str) -> Result<()>;

    /// Copy one file within this filesystem. Default streams data through the
    /// client; override for server-side copy.
    async fn cp_file(&self, src: &str, dst: &str) -> Result<()> {
        copy_via_stream(self, src, dst).await
    }

    /// Move one file. Default is copy + delete; override when the protocol
    /// can rename.
    async fn mv_file(&self, src: &str, dst: &str) -> Result<()> {
        if path::normalize(src) == path::normalize(dst) {
            return Ok(());
        }
        self.cp_file(src, dst).await?;
        self.rm_file(src).await
    }

    /// Upload a local file.
    ///
    /// The local side goes through [`crate::localio`] (the determinism seam
    /// for local files: `tokio::fs` in production).
    async fn put_file(&self, local: &Path, remote: &str, opts: &WriteOptions) -> Result<()> {
        let mut f = crate::localio::open(local).await?;
        let chunk = opts
            .block_size
            .unwrap_or(self.io_hints().request_size)
            .max(64 << 10);
        let mut w = self.open_write(remote, opts).await?;
        let res = async {
            loop {
                let mut buf = vec![0u8; chunk];
                let mut filled = 0;
                while filled < chunk {
                    let n = f.read(&mut buf[filled..]).await?;
                    if n == 0 {
                        break;
                    }
                    filled += n;
                }
                if filled == 0 {
                    break;
                }
                buf.truncate(filled);
                w.write(Bytes::from(buf)).await?;
                if filled < chunk {
                    break;
                }
            }
            w.close().await
        }
        .await;
        if res.is_err() {
            let _ = w.abort().await;
        }
        res
    }

    /// Download to a local file, fetching chunks concurrently and writing them
    /// in order. A partially written local file is removed on failure,
    /// including when the call is cancelled (its future dropped) after the
    /// local file was created.
    ///
    /// The local side goes through [`crate::localio`] (the determinism seam
    /// for local files: `tokio::fs` in production).
    async fn get_file(&self, remote: &str, local: &Path) -> Result<()> {
        let h = self.open_read(remote, &ReadOptions::default()).await?;
        let hints = h.io_hints();
        let size = h.size();
        // Armed once the local file exists; removes it if this future is
        // dropped before the download finishes (F-p1-004). The error path
        // below keeps its async removal; the guard only covers cancellation.
        let mut partial = RemoveOnDrop {
            path: local,
            armed: false,
        };
        let res = async {
            let mut f = crate::localio::create(local).await?;
            partial.armed = true;
            let chunks = split_range(0..size, hints.request_size.max(1) as u64);
            let mut s = stream::iter(chunks.into_iter().map(|r| {
                let h = &h;
                async move {
                    (
                        r.clone(),
                        h.read_at(r.start, (r.end - r.start) as usize).await,
                    )
                }
            }))
            .buffered(hints.max_concurrency.max(1));
            while let Some((r, chunk)) = s.next().await {
                let chunk = chunk?;
                let last = short_chunk_ends_copy(&*h, remote, r, &chunk).await?;
                f.write_all(&chunk).await?;
                if last {
                    break;
                }
            }
            f.flush().await?;
            Ok::<_, Error>(())
        }
        .await;
        let _ = h.close().await;
        if res.is_err() {
            let _ = crate::localio::remove_file(local).await;
        }
        partial.armed = false;
        res
    }

    /// Create an empty file, or truncate an existing one when `truncate`.
    /// Updating the timestamp of an existing file without truncation is only
    /// possible on hierarchical backends, which should override.
    async fn touch(&self, path: &str, truncate: bool) -> Result<()> {
        if !truncate && self.exists(path).await? {
            return Err(Error::unsupported(
                "touch without truncate on an existing file",
            ));
        }
        self.pipe_file(path, Bytes::new(), &WriteOptions::default())
            .await
    }

    /// Pre-signed URL valid for `expires`.
    async fn sign(&self, path: &str, expires: Duration) -> Result<String> {
        let _ = (path, expires);
        Err(Error::unsupported("sign"))
    }

    /// Drop cached listings/metadata for `path` (and its parents), or
    /// everything when `None`.
    fn invalidate_cache(&self, path: Option<&str>) {
        let _ = path;
    }

    /// Release pooled connections. The filesystem stays usable and reconnects
    /// lazily.
    async fn close(&self) -> Result<()> {
        Ok(())
    }
}

/// Default [`FileSystem::read_range`] implementation: open a handle, read
/// and close. Backends that override `read_range` fall back to it for the
/// cases their single-request path does not cover.
pub async fn read_range_via_handle<F: FileSystem + ?Sized>(
    fs: &F,
    path: &str,
    range: ByteRange,
    opts: &ReadOptions,
) -> Result<RangeRead> {
    let h = fs.open_read(path, opts).await?;
    let r = range.resolve(h.size());
    let out = if r.end > r.start {
        h.read_at(r.start, (r.end - r.start) as usize).await
    } else {
        Ok(Bytes::new())
    };
    let closed = h.close().await;
    let data = out?;
    closed?;
    // A handle whose size is not pinned may return fewer bytes than the
    // size at open promised; `range` describes what was read.
    let range = r.start..r.start + data.len() as u64;
    Ok(RangeRead {
        data,
        range,
        info: h.info().clone(),
    })
}

/// Default [`ReadHandle::read_ranges`] implementation: clamp to size,
/// coalesce with the handle's hints, fetch concurrently, slice results.
pub async fn read_ranges_coalesced<H: ReadHandle + ?Sized>(
    h: &H,
    ranges: &[Range<u64>],
) -> Result<Vec<Bytes>> {
    read_ranges_coalesced_within(h, ranges, h.size()).await
}

/// [`read_ranges_coalesced`] with ranges clamped to `size` instead of the
/// size at open: for handles whose size is not pinned
/// ([`ReadHandle::current_size`]) and whose caller knows the current size.
pub async fn read_ranges_coalesced_within<H: ReadHandle + ?Sized>(
    h: &H,
    ranges: &[Range<u64>],
    size: u64,
) -> Result<Vec<Bytes>> {
    let hints = h.io_hints();
    let clamped: Vec<Range<u64>> = ranges
        .iter()
        .map(|r| {
            let s = r.start.min(size);
            s..r.end.min(size).max(s)
        })
        .collect();
    let groups = plan_ranges(&clamped, &RangePolicy::plain(&hints));
    type Fetched = Result<(Vec<usize>, Range<u64>, Bytes)>;
    let fetched: Vec<Fetched> = stream::iter(groups.into_iter().map(|g| async move {
        let len = (g.range.end - g.range.start) as usize;
        let data = if len == 0 {
            Bytes::new()
        } else {
            h.read_at(g.range.start, len).await?
        };
        Ok((g.members, g.range, data))
    }))
    .buffer_unordered(hints.max_concurrency.max(1))
    .collect()
    .await;

    let mut out = vec![Bytes::new(); ranges.len()];
    for item in fetched {
        let (members, range, data) = item?;
        for i in members {
            let r = &clamped[i];
            if r.end <= r.start {
                continue;
            }
            let s = (r.start - range.start) as usize;
            let e = ((r.end - range.start) as usize).min(data.len());
            if s < e {
                out[i] = data.slice(s..e);
            }
        }
    }
    Ok(out)
}

/// Breadth-first recursive listing built on concurrent `ls` calls.
pub async fn find_bfs<F: FileSystem + ?Sized>(
    fs: &F,
    root: &str,
    opts: &FindOptions,
) -> Result<Vec<FileInfo>> {
    let root = path::normalize(root);
    let root_info = match fs.info(&root).await {
        Ok(i) => i,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    if !root_info.is_dir() {
        return Ok(vec![root_info]);
    }
    let conc = fs.io_hints().max_concurrency.max(1);
    let mut out = Vec::new();
    if opts.withdirs && !root.is_empty() {
        out.push(root_info);
    }
    let mut frontier = vec![root.clone()];
    let mut depth = 0usize;
    while !frontier.is_empty() {
        depth += 1;
        if opts.maxdepth.is_some_and(|m| depth > m) {
            break;
        }
        let dirs = std::mem::take(&mut frontier);
        let listings: Vec<(String, Result<Vec<FileInfo>>)> =
            stream::iter(dirs.into_iter().map(|d| async move {
                let r = fs.ls(&d).await;
                (d, r)
            }))
            .buffer_unordered(conc)
            .collect()
            .await;
        for (dir, listing) in listings {
            let entries = match listing {
                Ok(v) => v,
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            for e in entries {
                if path::normalize(&e.name) == dir {
                    continue;
                }
                if e.is_dir() {
                    frontier.push(e.name.clone());
                    if opts.withdirs {
                        out.push(e);
                    }
                } else {
                    out.push(e);
                }
            }
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// Removes a local file when dropped while `armed`: the cancellation half of
/// [`FileSystem::get_file`]'s "a partially written local file is removed on
/// failure" (an awaited removal cannot run when the future is dropped).
///
/// Removal is a synchronous `unlink` through [`crate::localio::sync`]. It
/// runs only on the cancellation path and is a single metadata syscall, so
/// doing it inline in `Drop` is preferred over spawning a task: a spawned
/// removal could still be pending when the caller (e.g. Python after a
/// `KeyboardInterrupt`) looks at the file, and there may be no runtime left
/// to spawn on. Residual gap: on a real disk, cancelling while `create`'s
/// blocking `open` is still in flight leaves the file it creates (the guard
/// is not armed yet, and arming earlier would remove a pre-existing file the
/// call may never have touched).
struct RemoveOnDrop<'a> {
    path: &'a Path,
    armed: bool,
}

impl Drop for RemoveOnDrop<'_> {
    fn drop(&mut self) {
        if self.armed {
            // Best effort, like the error path's removal: the file may
            // already be gone, and `Drop` has no way to report a failure.
            let _ = crate::localio::sync::remove_file(self.path);
        }
    }
}

/// Checks one chunk of a chunked copy ([`FileSystem::get_file`],
/// [`copy_via_stream`]) that fetches the planned ranges `0..size` several at a
/// time and writes them in order. Returns whether the copy must end after
/// writing `chunk` (the chunk reached the file's end).
///
/// A chunk shorter than `range` on a handle that is not pinned at open
/// ([`ReadHandle::current_size`] is `Some`) means the file shrank during the
/// copy (F-p1-003). Later chunks may already hold the old version's bytes, so
/// appending them would shift them to the wrong offsets. Instead:
/// - a non-empty short chunk ends at the file's current end: everything
///   written so far is a consistent (possibly torn) prefix of that length,
///   so the copy ends there, as fsspec's sequential `get_file` does;
/// - an empty chunk ends the copy if the file now ends exactly at its start;
/// - otherwise the file is now shorter than the bytes already copied (or grew
///   back after the empty read) and the copy fails with
///   [`ErrorKind::PreconditionFailed`] rather than returning a copy that
///   matches no version.
///
/// `current_size` is only asked on a short chunk, so the common path costs
/// nothing. Pinned handles are not changed here: a short read inside a pinned
/// file is a backend contract violation (F-p1-002, tracked separately).
async fn short_chunk_ends_copy<H: ReadHandle + ?Sized>(
    h: &H,
    path: &str,
    range: Range<u64>,
    chunk: &Bytes,
) -> Result<bool> {
    let want = range.end - range.start;
    let got = chunk.len() as u64;
    if got >= want {
        return Ok(false);
    }
    match h.current_size().await? {
        None => Ok(false),
        Some(_) if got > 0 => Ok(true),
        Some(cur) if cur == range.start => Ok(true),
        Some(cur) => Err(Error::new(
            ErrorKind::PreconditionFailed,
            format!(
                "file changed during copy: a read at offset {} returned no data \
                 and the file is now {cur} bytes long",
                range.start
            ),
        )
        .with_path(path)),
    }
}

/// Copy by streaming through the client, `request_size` at a time with a few
/// reads in flight.
pub async fn copy_via_stream<F: FileSystem + ?Sized>(fs: &F, src: &str, dst: &str) -> Result<()> {
    let h = fs.open_read(src, &ReadOptions::default()).await?;
    if h.info().is_dir() {
        return Err(Error::is_a_directory(src));
    }
    let hints = h.io_hints();
    let mut w = fs.open_write(dst, &WriteOptions::default()).await?;
    let res = async {
        let chunks = split_range(0..h.size(), hints.request_size.max(1) as u64);
        let mut s = stream::iter(chunks.into_iter().map(|r| {
            let h = &h;
            async move {
                (
                    r.clone(),
                    h.read_at(r.start, (r.end - r.start) as usize).await,
                )
            }
        }))
        .buffered(hints.max_concurrency.clamp(1, 4));
        while let Some((r, chunk)) = s.next().await {
            let chunk = chunk?;
            let last = short_chunk_ends_copy(&*h, src, r, &chunk).await?;
            w.write(chunk).await?;
            if last {
                break;
            }
        }
        w.close().await
    }
    .await;
    let _ = h.close().await;
    if res.is_err() {
        let _ = w.abort().await;
    }
    res
}
