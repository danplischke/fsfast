//! The local-file seam: file I/O on *local* paths done by code other than
//! `fsfast-local` (core's default `put_file`/`get_file`, backends' get/put
//! paths, credential, profile and config files).
//!
//! Determinism contract (docs/dst/contract.md): outside `fsfast-local`'s
//! `RealSys` and this module, production code does not call `std::fs` or
//! `tokio::fs`. The functions here mirror `tokio::fs` (same arguments, same
//! `std::io::Result` errors), so a call site moves over by changing the path
//! prefix.
//!
//! Without the `sim` feature every function is the `tokio::fs`/`std::fs`
//! call it mirrors and [`File`] is a newtype over `tokio::fs::File` (a
//! single-variant enum, so every `match` on it compiles away). With the
//! feature, each path-level call first reads one thread-local slot; per-byte
//! I/O on an open [`File`] has no extra check at all (the variant was chosen
//! at open). A simulator installs a [`LocalIo`] implementation per world;
//! [`MemLocalIo`] is a ready in-memory one with fault injection and
//! cancellation points (docs/DST_PLAN.md section 4.3).

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::Path;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::SystemTime;

use tokio::io::{AsyncRead, AsyncSeek, AsyncWrite, ReadBuf};

/// What kind of object a path names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum FileKind {
    /// A regular file.
    File,
    /// A directory.
    Dir,
    /// A symbolic link (only reported by functions that do not follow
    /// links: [`symlink_metadata`] and [`read_dir`]).
    Symlink,
    /// Anything else (FIFO, socket, device).
    Other,
}

/// Metadata of a local path or open [`File`]: the subset fsfast uses, and
/// that a simulated disk can produce.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Metadata {
    kind: FileKind,
    len: u64,
    modified: Option<SystemTime>,
    /// Unix owner (`st_uid`), when the platform has one.
    uid: Option<u32>,
    /// Unix permission bits (`st_mode & 0o7777`), when the platform has them.
    mode: Option<u32>,
}

impl Metadata {
    /// Metadata with the given fields (for [`LocalIo`] implementations).
    /// The Unix owner and mode are unset; see [`Metadata::with_unix`].
    pub fn new(kind: FileKind, len: u64, modified: Option<SystemTime>) -> Self {
        Metadata {
            kind,
            len,
            modified,
            uid: None,
            mode: None,
        }
    }

    /// Attach a Unix owner and permission bits (for [`LocalIo`]
    /// implementations); `mode` is masked to `0o7777`.
    pub fn with_unix(self, uid: u32, mode: u32) -> Self {
        Metadata {
            uid: Some(uid),
            mode: Some(mode & 0o7777),
            ..self
        }
    }

    /// The Unix owner (`st_uid`); `None` off Unix.
    pub fn unix_uid(&self) -> Option<u32> {
        self.uid
    }

    /// The Unix permission bits (`st_mode & 0o7777`); `None` off Unix.
    pub fn unix_mode(&self) -> Option<u32> {
        self.mode
    }

    fn from_std(md: &std::fs::Metadata) -> Self {
        let ft = md.file_type();
        let kind = if ft.is_file() {
            FileKind::File
        } else if ft.is_dir() {
            FileKind::Dir
        } else if ft.is_symlink() {
            FileKind::Symlink
        } else {
            FileKind::Other
        };
        let out = Metadata::new(kind, md.len(), md.modified().ok());
        #[cfg(unix)]
        let out = {
            use std::os::unix::fs::MetadataExt;
            out.with_unix(md.uid(), md.mode())
        };
        out
    }

    /// The object's kind.
    pub fn kind(&self) -> FileKind {
        self.kind
    }

    /// Whether this is a regular file.
    pub fn is_file(&self) -> bool {
        self.kind == FileKind::File
    }

    /// Whether this is a directory.
    pub fn is_dir(&self) -> bool {
        self.kind == FileKind::Dir
    }

    /// Size in bytes.
    pub fn len(&self) -> u64 {
        self.len
    }

    /// Whether the size is zero.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Last modification time, when the platform reports one.
    pub fn modified(&self) -> Option<SystemTime> {
        self.modified
    }
}

/// How to open a file; mirrors `std::fs::OpenOptions`, plus
/// [`OpenOptions::no_follow`] and [`OpenOptions::mode`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct OpenOptions {
    read: bool,
    write: bool,
    append: bool,
    truncate: bool,
    create: bool,
    create_new: bool,
    no_follow: bool,
    mode: Option<u32>,
}

impl OpenOptions {
    /// All options off.
    pub fn new() -> Self {
        Self::default()
    }

    /// Open for reading.
    pub fn read(&mut self, v: bool) -> &mut Self {
        self.read = v;
        self
    }

    /// Open for writing.
    pub fn write(&mut self, v: bool) -> &mut Self {
        self.write = v;
        self
    }

    /// Writes go to the end of the file.
    pub fn append(&mut self, v: bool) -> &mut Self {
        self.append = v;
        self
    }

    /// Truncate an existing file to zero length.
    pub fn truncate(&mut self, v: bool) -> &mut Self {
        self.truncate = v;
        self
    }

    /// Create the file if it does not exist.
    pub fn create(&mut self, v: bool) -> &mut Self {
        self.create = v;
        self
    }

    /// Create the file, failing if it exists.
    pub fn create_new(&mut self, v: bool) -> &mut Self {
        self.create_new = v;
        self
    }

    /// Whether reading was requested.
    pub fn is_read(&self) -> bool {
        self.read
    }

    /// Whether writing was requested.
    pub fn is_write(&self) -> bool {
        self.write
    }

    /// Whether appending was requested.
    pub fn is_append(&self) -> bool {
        self.append
    }

    /// Whether truncation was requested.
    pub fn is_truncate(&self) -> bool {
        self.truncate
    }

    /// Whether creation was requested.
    pub fn is_create(&self) -> bool {
        self.create
    }

    /// Whether exclusive creation was requested.
    pub fn is_create_new(&self) -> bool {
        self.create_new
    }

    /// Fail instead of following a final symlink (Unix `O_NOFOLLOW`, which
    /// reports `ELOOP`; Windows `FILE_FLAG_OPEN_REPARSE_POINT` plus a
    /// reparse-point check on the opened handle). Symlinks in parent
    /// components are still followed.
    pub fn no_follow(&mut self, v: bool) -> &mut Self {
        self.no_follow = v;
        self
    }

    /// Permission bits for a file this open creates (Unix
    /// `OpenOptionsExt::mode`, subject to the umask; ignored elsewhere).
    pub fn mode(&mut self, mode: u32) -> &mut Self {
        self.mode = Some(mode);
        self
    }

    /// Whether [`OpenOptions::no_follow`] is set.
    pub fn is_no_follow(&self) -> bool {
        self.no_follow
    }

    /// The mode set with [`OpenOptions::mode`].
    pub fn creation_mode(&self) -> Option<u32> {
        self.mode
    }

    fn to_tokio(self) -> tokio::fs::OpenOptions {
        let mut o = tokio::fs::OpenOptions::new();
        o.read(self.read)
            .write(self.write)
            .append(self.append)
            .truncate(self.truncate)
            .create(self.create)
            .create_new(self.create_new);
        #[cfg(unix)]
        {
            if self.no_follow {
                o.custom_flags(libc::O_NOFOLLOW);
            }
            if let Some(m) = self.mode {
                o.mode(m);
            }
        }
        #[cfg(windows)]
        if self.no_follow {
            /// `FILE_FLAG_OPEN_REPARSE_POINT`: open a reparse point itself.
            const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
            o.custom_flags(OPEN_REPARSE_POINT);
        }
        o
    }

    /// Open `path` with these options.
    pub async fn open(&self, path: impl AsRef<Path>) -> io::Result<File> {
        let path = path.as_ref();
        #[cfg(feature = "sim")]
        if let Some(io) = slot::current() {
            return io.open(path, self).await.map(File::sim);
        }
        #[allow(clippy::disallowed_methods)] // this is the seam
        let f = self.to_tokio().open(path).await?;
        // Windows has no `O_NOFOLLOW`: the reparse-point flag opened the
        // link itself, so refuse it here (on the handle, not the path).
        #[cfg(windows)]
        if self.no_follow && f.metadata().await?.file_type().is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{}: is a symbolic link", path.display()),
            ));
        }
        Ok(File::os(f))
    }
}

/// An open local file: `tokio::fs::File` in production. Implements tokio's
/// `AsyncRead`, `AsyncWrite` and `AsyncSeek`, so `AsyncReadExt` and friends
/// work as on a tokio file.
#[derive(Debug)]
pub struct File(Inner);

#[derive(Debug)]
enum Inner {
    Os(tokio::fs::File),
    #[cfg(feature = "sim")]
    Sim(Box<dyn LocalFile>),
}

impl File {
    fn os(f: tokio::fs::File) -> Self {
        File(Inner::Os(f))
    }

    #[cfg(feature = "sim")]
    fn sim(f: Box<dyn LocalFile>) -> Self {
        File(Inner::Sim(f))
    }

    /// Metadata of the open file.
    pub async fn metadata(&self) -> io::Result<Metadata> {
        match &self.0 {
            Inner::Os(f) => f.metadata().await.map(|m| Metadata::from_std(&m)),
            #[cfg(feature = "sim")]
            Inner::Sim(f) => f.metadata().await,
        }
    }

    /// Truncate or extend the file to `len` bytes.
    pub async fn set_len(&self, len: u64) -> io::Result<()> {
        match &self.0 {
            Inner::Os(f) => f.set_len(len).await,
            #[cfg(feature = "sim")]
            Inner::Sim(f) => f.set_len(len).await,
        }
    }

    /// Flush data and metadata to the device.
    pub async fn sync_all(&self) -> io::Result<()> {
        match &self.0 {
            Inner::Os(f) => f.sync_all().await,
            #[cfg(feature = "sim")]
            Inner::Sim(f) => f.sync_all().await,
        }
    }
}

impl AsyncRead for File {
    #[inline]
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match &mut self.get_mut().0 {
            Inner::Os(f) => Pin::new(f).poll_read(cx, buf),
            #[cfg(feature = "sim")]
            Inner::Sim(f) => Pin::new(&mut **f).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for File {
    #[inline]
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match &mut self.get_mut().0 {
            Inner::Os(f) => Pin::new(f).poll_write(cx, buf),
            #[cfg(feature = "sim")]
            Inner::Sim(f) => Pin::new(&mut **f).poll_write(cx, buf),
        }
    }

    #[inline]
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match &mut self.get_mut().0 {
            Inner::Os(f) => Pin::new(f).poll_flush(cx),
            #[cfg(feature = "sim")]
            Inner::Sim(f) => Pin::new(&mut **f).poll_flush(cx),
        }
    }

    #[inline]
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match &mut self.get_mut().0 {
            Inner::Os(f) => Pin::new(f).poll_shutdown(cx),
            #[cfg(feature = "sim")]
            Inner::Sim(f) => Pin::new(&mut **f).poll_shutdown(cx),
        }
    }
}

impl AsyncSeek for File {
    #[inline]
    fn start_seek(self: Pin<&mut Self>, pos: io::SeekFrom) -> io::Result<()> {
        match &mut self.get_mut().0 {
            Inner::Os(f) => Pin::new(f).start_seek(pos),
            #[cfg(feature = "sim")]
            Inner::Sim(f) => Pin::new(&mut **f).start_seek(pos),
        }
    }

    #[inline]
    fn poll_complete(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<u64>> {
        match &mut self.get_mut().0 {
            Inner::Os(f) => Pin::new(f).poll_complete(cx),
            #[cfg(feature = "sim")]
            Inner::Sim(f) => Pin::new(&mut **f).poll_complete(cx),
        }
    }
}

/// Open `path` for reading (`tokio::fs::File::open`).
pub async fn open(path: impl AsRef<Path>) -> io::Result<File> {
    OpenOptions::new().read(true).open(path).await
}

/// Create or truncate `path` for writing (`tokio::fs::File::create`).
pub async fn create(path: impl AsRef<Path>) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)
        .await
}

/// Read a whole file (`tokio::fs::read`).
pub async fn read(path: impl AsRef<Path>) -> io::Result<Vec<u8>> {
    let path = path.as_ref();
    #[cfg(feature = "sim")]
    if slot::current().is_some() {
        use tokio::io::AsyncReadExt;
        let mut out = Vec::new();
        open(path).await?.read_to_end(&mut out).await?;
        return Ok(out);
    }
    #[allow(clippy::disallowed_methods)] // this is the seam
    tokio::fs::read(path).await
}

/// Read a whole UTF-8 file (`tokio::fs::read_to_string`).
pub async fn read_to_string(path: impl AsRef<Path>) -> io::Result<String> {
    let path = path.as_ref();
    #[cfg(feature = "sim")]
    if slot::current().is_some() {
        return String::from_utf8(read(path).await?)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e));
    }
    #[allow(clippy::disallowed_methods)] // this is the seam
    tokio::fs::read_to_string(path).await
}

/// Create or replace a file with `contents` (`tokio::fs::write`).
pub async fn write(path: impl AsRef<Path>, contents: impl AsRef<[u8]>) -> io::Result<()> {
    let path = path.as_ref();
    #[cfg(feature = "sim")]
    if slot::current().is_some() {
        use tokio::io::AsyncWriteExt;
        let mut f = create(path).await?;
        f.write_all(contents.as_ref()).await?;
        return f.flush().await;
    }
    #[allow(clippy::disallowed_methods)] // this is the seam
    tokio::fs::write(path, contents).await
}

/// Remove a file (`tokio::fs::remove_file`).
pub async fn remove_file(path: impl AsRef<Path>) -> io::Result<()> {
    let path = path.as_ref();
    #[cfg(feature = "sim")]
    if let Some(io) = slot::current() {
        return io.remove_file(path).await;
    }
    #[allow(clippy::disallowed_methods)] // this is the seam
    tokio::fs::remove_file(path).await
}

/// Rename a file or directory (`tokio::fs::rename`).
pub async fn rename(from: impl AsRef<Path>, to: impl AsRef<Path>) -> io::Result<()> {
    let (from, to) = (from.as_ref(), to.as_ref());
    #[cfg(feature = "sim")]
    if let Some(io) = slot::current() {
        return io.rename(from, to).await;
    }
    #[allow(clippy::disallowed_methods)] // this is the seam
    tokio::fs::rename(from, to).await
}

/// Metadata of a path, following symlinks (`tokio::fs::metadata`).
pub async fn metadata(path: impl AsRef<Path>) -> io::Result<Metadata> {
    let path = path.as_ref();
    #[cfg(feature = "sim")]
    if let Some(io) = slot::current() {
        return io.metadata(path).await;
    }
    #[allow(clippy::disallowed_methods)] // this is the seam
    tokio::fs::metadata(path)
        .await
        .map(|m| Metadata::from_std(&m))
}

/// Create a directory and its missing parents (`tokio::fs::create_dir_all`).
pub async fn create_dir_all(path: impl AsRef<Path>) -> io::Result<()> {
    let path = path.as_ref();
    #[cfg(feature = "sim")]
    if let Some(io) = slot::current() {
        return io.create_dir_all(path).await;
    }
    #[allow(clippy::disallowed_methods)] // this is the seam
    tokio::fs::create_dir_all(path).await
}

/// Metadata of a path without following a final symlink
/// (`tokio::fs::symlink_metadata`): a symlink reports [`FileKind::Symlink`].
pub async fn symlink_metadata(path: impl AsRef<Path>) -> io::Result<Metadata> {
    let path = path.as_ref();
    #[cfg(feature = "sim")]
    if let Some(io) = slot::current() {
        return io.symlink_metadata(path).await;
    }
    #[allow(clippy::disallowed_methods)] // this is the seam
    tokio::fs::symlink_metadata(path)
        .await
        .map(|m| Metadata::from_std(&m))
}

/// [`create_dir_all`] with `mode` for the directories it creates (Unix
/// `DirBuilder::mode`, subject to the umask; ignored elsewhere). Existing
/// directories keep their mode.
pub async fn create_dir_all_mode(path: impl AsRef<Path>, mode: u32) -> io::Result<()> {
    let path = path.as_ref();
    #[cfg(feature = "sim")]
    if let Some(io) = slot::current() {
        return io.create_dir_all_mode(path, mode).await;
    }
    #[allow(clippy::disallowed_methods)] // this is the seam
    let mut b = tokio::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    b.mode(mode);
    #[cfg(not(unix))]
    let _ = mode;
    b.create(path).await
}

/// One entry of [`read_dir`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntry {
    name: OsString,
    kind: FileKind,
}

impl DirEntry {
    /// An entry (for [`LocalIo`] implementations).
    pub fn new(name: OsString, kind: FileKind) -> Self {
        DirEntry { name, kind }
    }

    /// The entry's file name (no directory part).
    pub fn file_name(&self) -> &OsStr {
        &self.name
    }

    /// The entry's kind, without following symlinks (a symlink reports
    /// [`FileKind::Symlink`]).
    pub fn kind(&self) -> FileKind {
        self.kind
    }
}

/// Sort entries by the bytes of their names: the order [`read_dir`]
/// promises, so that decisions taken while iterating are deterministic.
fn sort_entries(entries: &mut [DirEntry]) {
    entries.sort_by(|a, b| a.name.as_encoded_bytes().cmp(b.name.as_encoded_bytes()));
}

fn kind_of(ft: std::fs::FileType) -> FileKind {
    if ft.is_symlink() {
        FileKind::Symlink
    } else if ft.is_file() {
        FileKind::File
    } else if ft.is_dir() {
        FileKind::Dir
    } else {
        FileKind::Other
    }
}

/// The entries of a directory, without `.` and `..`, **sorted by name
/// bytes** (`std::fs::read_dir` order is unspecified). Each entry's kind
/// does not follow symlinks. Meant for small directories: the listing is
/// collected before it is returned.
pub async fn read_dir(path: impl AsRef<Path>) -> io::Result<Vec<DirEntry>> {
    let path = path.as_ref();
    #[cfg(feature = "sim")]
    if let Some(io) = slot::current() {
        let mut v = io.read_dir(path).await?;
        // The order is part of the contract, whatever the implementation.
        sort_entries(&mut v);
        return Ok(v);
    }
    #[allow(clippy::disallowed_methods)] // this is the seam
    let mut rd = tokio::fs::read_dir(path).await?;
    let mut out = Vec::new();
    while let Some(e) = rd.next_entry().await? {
        out.push(DirEntry::new(e.file_name(), kind_of(e.file_type().await?)));
    }
    sort_entries(&mut out);
    Ok(out)
}

/// The uid that files the process trusts must be owned by (Unix `getuid`;
/// `None` elsewhere). Behind the seam so simulated worlds can model
/// foreign-owned files.
pub fn current_uid() -> Option<u32> {
    #[cfg(feature = "sim")]
    if let Some(io) = slot::current() {
        return io.current_uid();
    }
    #[cfg(unix)]
    {
        // dst-allow(process-identity): this is the seam
        // SAFETY: `getuid` takes no arguments, touches no memory we own and
        // cannot fail (POSIX: "shall always be successful").
        Some(unsafe { libc::getuid() })
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// Synchronous variants, for code that already runs in a blocking context
/// (inside a [`crate::blocking()`] closure, or a constructor that reads a
/// small config file). Never call these on an async runtime worker.
pub mod sync {
    use std::io;
    use std::path::Path;

    use super::Metadata;

    /// Read a whole file (`std::fs::read`).
    pub fn read(path: impl AsRef<Path>) -> io::Result<Vec<u8>> {
        let path = path.as_ref();
        #[cfg(feature = "sim")]
        if let Some(io) = super::slot::current() {
            return io.read_sync(path);
        }
        #[allow(clippy::disallowed_methods)] // this is the seam
        std::fs::read(path)
    }

    /// Read a whole UTF-8 file (`std::fs::read_to_string`).
    pub fn read_to_string(path: impl AsRef<Path>) -> io::Result<String> {
        let path = path.as_ref();
        #[cfg(feature = "sim")]
        if super::slot::current().is_some() {
            return String::from_utf8(read(path)?)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e));
        }
        #[allow(clippy::disallowed_methods)] // this is the seam
        std::fs::read_to_string(path)
    }

    /// Metadata of a path, following symlinks (`std::fs::metadata`).
    pub fn metadata(path: impl AsRef<Path>) -> io::Result<Metadata> {
        let path = path.as_ref();
        #[cfg(feature = "sim")]
        if let Some(io) = super::slot::current() {
            return io.metadata_sync(path);
        }
        #[allow(clippy::disallowed_methods)] // this is the seam
        std::fs::metadata(path).map(|m| Metadata::from_std(&m))
    }

    /// Remove a file (`std::fs::remove_file`). For cleanup in `Drop`, where
    /// the async [`super::remove_file`] cannot be awaited.
    pub fn remove_file(path: impl AsRef<Path>) -> io::Result<()> {
        let path = path.as_ref();
        #[cfg(feature = "sim")]
        if let Some(io) = super::slot::current() {
            return io.remove_file_sync(path);
        }
        #[allow(clippy::disallowed_methods)] // this is the seam
        std::fs::remove_file(path)
    }
}

#[cfg(feature = "sim")]
mod mem;
#[cfg(feature = "sim")]
pub use mem::{LocalOp, LocalOpKind, MemLocalIo};
#[cfg(feature = "sim")]
pub use sim_impl::{LocalFile, LocalIo, install, unsupported};

#[cfg(feature = "sim")]
mod slot {
    crate::sim::hook_slot!(super::LocalIo);
}

/// Whether a simulator installed this seam's hook on the current thread
/// (`sim::in_world`).
#[cfg(feature = "sim")]
pub(crate) fn sim_installed() -> bool {
    slot::current().is_some()
}

#[cfg(feature = "sim")]
mod sim_impl {
    use std::io;
    use std::path::Path;
    use std::sync::Arc;

    use async_trait::async_trait;
    use tokio::io::{AsyncRead, AsyncSeek, AsyncWrite};

    use super::{DirEntry, Metadata, OpenOptions};
    use crate::sim::HookGuard;

    /// The error the defaulted [`LocalIo`] methods return for an operation
    /// an implementation does not model (`ErrorKind::Unsupported`).
    pub fn unsupported(op: &str) -> io::Error {
        io::Error::new(
            io::ErrorKind::Unsupported,
            format!("{op}: not supported by this simulated disk"),
        )
    }

    /// An open file of a simulated local disk (feature `sim`).
    #[async_trait]
    pub trait LocalFile:
        AsyncRead + AsyncWrite + AsyncSeek + Send + Sync + Unpin + std::fmt::Debug + 'static
    {
        /// Metadata of the open file.
        async fn metadata(&self) -> io::Result<Metadata>;
        /// Truncate or extend to `len` bytes.
        async fn set_len(&self, len: u64) -> io::Result<()>;
        /// Flush to the (simulated) device.
        async fn sync_all(&self) -> io::Result<()>;
    }

    /// A simulated local disk (feature `sim`). Errors follow the POSIX
    /// conventions `std::fs` reports (`NotFound`, `AlreadyExists`,
    /// `IsADirectory`, ...), so production error mapping is exercised.
    #[async_trait]
    pub trait LocalIo: Send + Sync + 'static {
        /// Open `path`.
        async fn open(&self, path: &Path, opts: &OpenOptions) -> io::Result<Box<dyn LocalFile>>;
        /// Metadata of `path`.
        async fn metadata(&self, path: &Path) -> io::Result<Metadata>;
        /// Remove the file `path`.
        async fn remove_file(&self, path: &Path) -> io::Result<()>;
        /// Rename `from` to `to`, replacing a file at `to`.
        async fn rename(&self, from: &Path, to: &Path) -> io::Result<()>;
        /// Create `path` and its missing parents.
        async fn create_dir_all(&self, path: &Path) -> io::Result<()>;
        /// Read a whole file, synchronously.
        fn read_sync(&self, path: &Path) -> io::Result<Vec<u8>>;
        /// Metadata of `path`, synchronously.
        fn metadata_sync(&self, path: &Path) -> io::Result<Metadata>;
        /// Remove the file `path`, synchronously (used from `Drop` guards,
        /// e.g. core `get_file` removing a partial download when it is
        /// cancelled). The provided default drives [`LocalIo::remove_file`]
        /// to completion on the current thread, which is correct for
        /// implementations whose futures do not wait on an external event
        /// (`MemLocalIo` overrides it with a direct removal).
        fn remove_file_sync(&self, path: &Path) -> io::Result<()> {
            futures::executor::block_on(self.remove_file(path))
        }
        /// The entries of the directory `path` (any order: the seam sorts
        /// them). Default: [`unsupported`].
        async fn read_dir(&self, path: &Path) -> io::Result<Vec<DirEntry>> {
            let _ = path;
            Err(unsupported("read_dir"))
        }
        /// Metadata of `path` without following a final symlink. Default:
        /// [`LocalIo::metadata`] (right for a disk without symlinks).
        async fn symlink_metadata(&self, path: &Path) -> io::Result<Metadata> {
            self.metadata(path).await
        }
        /// [`LocalIo::create_dir_all`] with a mode for the directories it
        /// creates. Default: ignores the mode.
        async fn create_dir_all_mode(&self, path: &Path, mode: u32) -> io::Result<()> {
            let _ = mode;
            self.create_dir_all(path).await
        }
        /// The uid [`super::current_uid`] reports. Default: `None`.
        fn current_uid(&self) -> Option<u32> {
            None
        }
    }

    /// Route local file I/O on this thread to `io` until the guard is
    /// dropped.
    pub fn install(io: Arc<dyn LocalIo>) -> HookGuard {
        super::slot::install_slot(Some(io))
    }
}

#[cfg(test)]
mod tests;
