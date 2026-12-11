//! [`MemLocalIo`]: an in-memory local disk for simulation, until the full
//! simulated POSIX disk of docs/DST_PLAN.md section 8.6 exists.
//!
//! Semantics follow POSIX/`std::fs` for the operations [`super::LocalIo`]
//! has: parents must exist, `create_new` on an existing path is
//! `AlreadyExists`, files are shared between open handles (a write through
//! one is visible through another), removing a file leaves open handles
//! working on the unlinked data, rename replaces a file at the target.
//!
//! Knobs for simulation:
//! * a fault hook consulted before every operation (open, each read or
//!   write call, flush, metadata, remove, rename, ...); returning an error
//!   fails that operation with no effect, and the hook doubles as an
//!   operation observer for a trace;
//! * yield points: every operation first returns `Pending` once (and wakes
//!   itself), so every operation is a cancellation point;
//! * a cap on the bytes moved per read or write call (short reads and
//!   writes);
//! * Unix ownership and permissions (ADR-0004 section 5): every node has an
//!   owner and permission bits, new nodes are owned by the disk's current
//!   uid ([`MemLocalIo::set_current_uid`], default `None`, which owns new
//!   nodes as uid 0), creation modes are masked with a fixed umask of
//!   `0o022`, and [`MemLocalIo::set_owner`]/[`MemLocalIo::set_mode`] plant
//!   foreign-owned or group-writable files;
//! * symlinks ([`MemLocalIo::insert_symlink`]): a final symlink is followed
//!   by `open`, `metadata`, `read_dir` and the sync reads (up to 40 hops,
//!   then `ELOOP`), not by `symlink_metadata`, `read_dir` entry kinds,
//!   `remove_file` or `rename`; `open` with `no_follow` fails with `ELOOP`
//!   on one. Symlinks in parent components are not modelled (an operation
//!   through one fails with `Unsupported`).

use std::collections::BTreeMap;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll};
use std::time::SystemTime;

use async_trait::async_trait;
use tokio::io::{AsyncRead, AsyncSeek, AsyncWrite, ReadBuf};

use super::{DirEntry, FileKind, LocalFile, LocalIo, Metadata, OpenOptions};

/// The kind of a [`LocalOp`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum LocalOpKind {
    /// Opening a file.
    Open,
    /// One read call on an open file.
    Read,
    /// One write call on an open file.
    Write,
    /// A flush or shutdown of an open file.
    Flush,
    /// A seek on an open file.
    Seek,
    /// Metadata of a path or open file.
    Metadata,
    /// `set_len` on an open file.
    SetLen,
    /// `sync_all` on an open file.
    Sync,
    /// Removing a file.
    Remove,
    /// Renaming (`path` is the source, `to` the target).
    Rename,
    /// Creating directories.
    CreateDir,
    /// Listing a directory.
    ReadDir,
    /// Metadata of a path without following a final symlink.
    SymlinkMetadata,
    /// Creating directories with a mode.
    CreateDirMode,
}

/// One operation on a [`MemLocalIo`], as passed to its fault hook.
#[derive(Debug, Clone, Copy)]
pub struct LocalOp<'a> {
    /// What is being done.
    pub kind: LocalOpKind,
    /// The path concerned (for operations on an open file: the path it was
    /// opened as).
    pub path: &'a Path,
    /// The rename target.
    pub to: Option<&'a Path>,
}

type FaultHook = dyn Fn(&LocalOp<'_>) -> Option<io::Error> + Send + Sync;

#[derive(Debug)]
struct FileData {
    data: Vec<u8>,
    modified: SystemTime,
    uid: u32,
    mode: u32,
}

type FileRef = Arc<Mutex<FileData>>;

/// Owner and permission bits of a directory or symlink (a file keeps its
/// own in [`FileData`], so open handles see changes).
#[derive(Debug, Clone, Copy)]
struct Attrs {
    modified: SystemTime,
    uid: u32,
    mode: u32,
}

#[derive(Debug, Clone)]
enum Node {
    File(FileRef),
    Dir(Attrs),
    Symlink(PathBuf, Attrs),
}

/// The fixed umask applied to creation modes.
const UMASK: u32 = 0o022;
/// Default permission bits before the umask (what `open(O_CREAT)` and
/// `mkdir` get from `std`).
const FILE_MODE: u32 = 0o666;
const DIR_MODE: u32 = 0o777;
/// Hops after which symlink resolution fails with `ELOOP` (Linux: 40).
const MAX_HOPS: usize = 40;

struct Shared {
    nodes: Mutex<BTreeMap<PathBuf, Node>>,
    fault: Mutex<Option<Arc<FaultHook>>>,
    yields: AtomicBool,
    max_io: AtomicUsize,
    ops: AtomicU64,
    current_uid: Mutex<Option<u32>>,
}

/// An in-memory local disk implementing [`LocalIo`] (feature `sim`).
/// Cloning gives another handle on the same disk.
#[derive(Clone)]
pub struct MemLocalIo {
    shared: Arc<Shared>,
}

impl Default for MemLocalIo {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for MemLocalIo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemLocalIo")
            .field("paths", &self.paths())
            .finish_non_exhaustive()
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    // A panic in a fault hook must not wedge the disk for the rest of a run.
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn now() -> SystemTime {
    crate::clock::wall_now()
}

/// Lexically normalised absolute-or-relative key: drops `.` and repeated
/// separators, resolves `..` against earlier components.
fn key(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn is_root(p: &Path) -> bool {
    p.as_os_str().is_empty() || p.parent().is_none()
}

fn not_found(p: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::NotFound,
        format!("{}: not found", p.display()),
    )
}

fn err(kind: io::ErrorKind, p: &Path, what: &str) -> io::Error {
    io::Error::new(kind, format!("{}: {what}", p.display()))
}

/// `ELOOP`, as the real disk reports it (`raw_os_error()` is `ELOOP` on
/// Unix, so callers' error mapping is exercised).
fn eloop(_p: &Path) -> io::Error {
    #[cfg(unix)]
    {
        io::Error::from_raw_os_error(libc::ELOOP)
    }
    #[cfg(not(unix))]
    {
        err(
            io::ErrorKind::Other,
            _p,
            "too many levels of symbolic links",
        )
    }
}

fn symlink_parent(p: &Path) -> io::Error {
    err(
        io::ErrorKind::Unsupported,
        p,
        "a symlink in a parent component is not modelled",
    )
}

impl Node {
    fn metadata(&self) -> Metadata {
        match self {
            Node::File(f) => {
                let f = lock(f);
                Metadata::new(FileKind::File, f.data.len() as u64, Some(f.modified))
                    .with_unix(f.uid, f.mode)
            }
            Node::Dir(a) => {
                Metadata::new(FileKind::Dir, 0, Some(a.modified)).with_unix(a.uid, a.mode)
            }
            Node::Symlink(t, a) => Metadata::new(
                FileKind::Symlink,
                t.as_os_str().len() as u64,
                Some(a.modified),
            )
            .with_unix(a.uid, a.mode),
        }
    }

    fn kind(&self) -> FileKind {
        match self {
            Node::File(_) => FileKind::File,
            Node::Dir(_) => FileKind::Dir,
            Node::Symlink(..) => FileKind::Symlink,
        }
    }
}

/// Follow `k` while it names a symlink: the key of the final non-symlink
/// path (which may not exist). Relative targets resolve against the
/// link's parent.
fn resolve(nodes: &BTreeMap<PathBuf, Node>, k: &Path, shown: &Path) -> io::Result<PathBuf> {
    let mut k = k.to_path_buf();
    for _ in 0..MAX_HOPS {
        match nodes.get(&k) {
            Some(Node::Symlink(t, _)) => {
                k = match k.parent() {
                    Some(parent) => key(&parent.join(t)),
                    None => key(t),
                };
            }
            _ => return Ok(k),
        }
    }
    Err(eloop(shown))
}

impl MemLocalIo {
    /// An empty disk (only the root directory exists).
    pub fn new() -> Self {
        MemLocalIo {
            shared: Arc::new(Shared {
                nodes: Mutex::new(BTreeMap::new()),
                fault: Mutex::new(None),
                yields: AtomicBool::new(false),
                max_io: AtomicUsize::new(usize::MAX),
                ops: AtomicU64::new(0),
                current_uid: Mutex::new(None),
            }),
        }
    }

    /// Install (or clear) the fault hook. It sees every operation before its
    /// effect; an error it returns fails the operation with no effect.
    pub fn set_fault(
        &self,
        hook: Option<impl Fn(&LocalOp<'_>) -> Option<io::Error> + Send + Sync + 'static>,
    ) {
        *lock(&self.shared.fault) = hook.map(|h| Arc::new(h) as Arc<FaultHook>);
    }

    /// Make every operation return `Pending` once before it acts.
    pub fn set_yields(&self, on: bool) {
        self.shared.yields.store(on, Ordering::Relaxed);
    }

    /// Cap the bytes one read or write call moves (`None`: no cap). A cap
    /// of zero is treated as one.
    pub fn set_max_io(&self, cap: Option<usize>) {
        self.shared
            .max_io
            .store(cap.unwrap_or(usize::MAX).max(1), Ordering::Relaxed);
    }

    /// Operations performed so far (each counted before its fault check).
    pub fn op_count(&self) -> u64 {
        self.shared.ops.load(Ordering::Relaxed)
    }

    /// Set the uid [`super::current_uid`] reports while this disk is
    /// installed, which also owns the nodes created from now on (`None`:
    /// reported as `None`, new nodes owned by uid 0).
    pub fn set_current_uid(&self, uid: Option<u32>) {
        *lock(&self.shared.current_uid) = uid;
    }

    fn owner(&self) -> u32 {
        lock(&self.shared.current_uid).unwrap_or(0)
    }

    fn attrs(&self, mode: u32) -> Attrs {
        Attrs {
            modified: now(),
            uid: self.owner(),
            mode: mode & !UMASK & 0o7777,
        }
    }

    fn new_file(&self, data: Vec<u8>, mode: u32) -> FileRef {
        Arc::new(Mutex::new(FileData {
            data,
            modified: now(),
            uid: self.owner(),
            mode: mode & !UMASK & 0o7777,
        }))
    }

    /// Create a file with `data` (mode `0o644`, owned by the current uid),
    /// creating missing parent directories.
    pub fn insert_file(&self, path: impl AsRef<Path>, data: impl Into<Vec<u8>>) {
        let k = key(path.as_ref());
        let file = self.new_file(data.into(), FILE_MODE);
        let mut nodes = lock(&self.shared.nodes);
        if let Some(parent) = k.parent() {
            self.mkdirs(&mut nodes, parent, DIR_MODE)
                .expect("insert_file: a parent is a file");
        }
        nodes.insert(k, Node::File(file));
    }

    /// Create (or replace) a symlink at `path` pointing to `target` (which
    /// need not exist), creating missing parent directories.
    pub fn insert_symlink(&self, path: impl AsRef<Path>, target: impl AsRef<Path>) {
        let k = key(path.as_ref());
        // A symlink's own permission bits are always 0o777 on Linux: the
        // umask does not apply (`self.attrs` would mask it to 0o755).
        let attrs = Attrs {
            mode: 0o777,
            ..self.attrs(0o777)
        };
        let mut nodes = lock(&self.shared.nodes);
        if let Some(parent) = k.parent() {
            self.mkdirs(&mut nodes, parent, DIR_MODE)
                .expect("insert_symlink: a parent is a file");
        }
        nodes.insert(k, Node::Symlink(target.as_ref().to_path_buf(), attrs));
    }

    /// Change the owner of the node at `path` (not following a symlink).
    /// Returns whether it exists.
    pub fn set_owner(&self, path: impl AsRef<Path>, uid: u32) -> bool {
        self.update_attrs(path.as_ref(), |u, _| *u = uid)
    }

    /// Change the permission bits of the node at `path` (masked to
    /// `0o7777`, no umask; not following a symlink). Returns whether it
    /// exists.
    pub fn set_mode(&self, path: impl AsRef<Path>, mode: u32) -> bool {
        self.update_attrs(path.as_ref(), |_, m| *m = mode & 0o7777)
    }

    fn update_attrs(&self, path: &Path, f: impl FnOnce(&mut u32, &mut u32)) -> bool {
        match lock(&self.shared.nodes).get_mut(&key(path)) {
            Some(Node::File(file)) => {
                let mut d = lock(file);
                let d = &mut *d;
                f(&mut d.uid, &mut d.mode);
                true
            }
            Some(Node::Dir(a)) | Some(Node::Symlink(_, a)) => {
                f(&mut a.uid, &mut a.mode);
                true
            }
            None => false,
        }
    }

    /// Create `dir` and its missing ancestors with `mode` (before the
    /// umask).
    fn mkdirs(&self, nodes: &mut BTreeMap<PathBuf, Node>, dir: &Path, mode: u32) -> io::Result<()> {
        if is_root(dir) {
            return Ok(());
        }
        match nodes.get(dir) {
            Some(Node::Dir(_)) => return Ok(()),
            Some(Node::File(_)) => {
                return Err(err(io::ErrorKind::NotADirectory, dir, "not a directory"));
            }
            Some(Node::Symlink(..)) => {
                let r = resolve(nodes, dir, dir)?;
                return match nodes.get(&r) {
                    Some(Node::Dir(_)) => Ok(()),
                    Some(_) => Err(err(io::ErrorKind::NotADirectory, dir, "not a directory")),
                    // A dangling symlink: `mkdir` fails with EEXIST.
                    None => Err(err(io::ErrorKind::AlreadyExists, dir, "file exists")),
                };
            }
            None => {}
        }
        if let Some(parent) = dir.parent() {
            self.mkdirs(nodes, parent, mode)?;
        }
        nodes.insert(dir.to_path_buf(), Node::Dir(self.attrs(mode)));
        Ok(())
    }

    /// The contents of the file at `path`, if it is one.
    pub fn file(&self, path: impl AsRef<Path>) -> Option<Vec<u8>> {
        match lock(&self.shared.nodes).get(&key(path.as_ref())) {
            Some(Node::File(f)) => Some(lock(f).data.clone()),
            _ => None,
        }
    }

    /// Every file and directory, in path order (directories end in `/`).
    pub fn paths(&self) -> Vec<String> {
        lock(&self.shared.nodes)
            .iter()
            .map(|(p, n)| match n {
                Node::File(_) => p.display().to_string(),
                Node::Dir(_) => format!("{}/", p.display()),
                Node::Symlink(t, _) => format!("{} -> {}", p.display(), t.display()),
            })
            .collect()
    }

    fn check(&self, kind: LocalOpKind, path: &Path, to: Option<&Path>) -> io::Result<()> {
        self.shared.ops.fetch_add(1, Ordering::Relaxed);
        let hook = lock(&self.shared.fault).clone();
        match hook.and_then(|h| h(&LocalOp { kind, path, to })) {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    async fn yield_point(&self) {
        if self.shared.yields.load(Ordering::Relaxed) {
            YieldOnce(false).await;
        }
    }

    fn max_io(&self) -> usize {
        self.shared.max_io.load(Ordering::Relaxed)
    }

    /// Metadata of `path`, following a final symlink when `follow`.
    fn stat(&self, path: &Path, follow: bool) -> io::Result<Metadata> {
        let k = key(path);
        if is_root(&k) {
            return Ok(Metadata::new(FileKind::Dir, 0, None).with_unix(0, 0o755));
        }
        let nodes = lock(&self.shared.nodes);
        no_symlink_parent(&nodes, &k)?;
        let k = if follow {
            resolve(&nodes, &k, path)?
        } else {
            k
        };
        match nodes.get(&k) {
            Some(n) => Ok(n.metadata()),
            None => Err(not_found(path)),
        }
    }
}

/// Refuse an operation whose parent component is a symlink (not modelled).
/// Nothing else about the parent is checked: each operation keeps its own
/// parent handling.
fn no_symlink_parent(nodes: &BTreeMap<PathBuf, Node>, k: &Path) -> io::Result<()> {
    match k.parent().map(|p| nodes.get(p)) {
        Some(Some(Node::Symlink(..))) => Err(symlink_parent(k)),
        _ => Ok(()),
    }
}

/// Whether the parent of `k` exists as a directory.
fn parent_ok(nodes: &BTreeMap<PathBuf, Node>, k: &Path) -> io::Result<()> {
    match k.parent() {
        None => Ok(()),
        Some(p) if is_root(p) => Ok(()),
        Some(p) => match nodes.get(p) {
            Some(Node::Dir(_)) => Ok(()),
            Some(Node::File(_)) => Err(err(io::ErrorKind::NotADirectory, p, "not a directory")),
            Some(Node::Symlink(..)) => Err(symlink_parent(k)),
            None => Err(not_found(k)),
        },
    }
}

#[async_trait]
impl LocalIo for MemLocalIo {
    async fn open(&self, path: &Path, opts: &OpenOptions) -> io::Result<Box<dyn LocalFile>> {
        self.yield_point().await;
        self.check(LocalOpKind::Open, path, None)?;
        let writable = opts.write || opts.append;
        if !opts.read && !writable {
            return Err(err(io::ErrorKind::InvalidInput, path, "no access mode"));
        }
        if (opts.create || opts.create_new || opts.truncate) && !writable {
            return Err(err(
                io::ErrorKind::InvalidInput,
                path,
                "create/truncate without write access",
            ));
        }
        let k = key(path);
        if is_root(&k) {
            return Err(err(io::ErrorKind::IsADirectory, path, "is a directory"));
        }
        let mut nodes = lock(&self.shared.nodes);
        no_symlink_parent(&nodes, &k)?;
        // POSIX order: `O_CREAT|O_EXCL` fails on any existing name (a
        // symlink included, dangling or not); `O_NOFOLLOW` fails on a final
        // symlink; otherwise a final symlink is followed.
        match nodes.get(&k) {
            Some(_) if opts.create_new => {
                return Err(err(io::ErrorKind::AlreadyExists, path, "file exists"));
            }
            Some(Node::Symlink(..)) if opts.no_follow => return Err(eloop(path)),
            _ => {}
        }
        let k = resolve(&nodes, &k, path)?;
        let file = match nodes.get(&k) {
            Some(Node::Dir(_)) => {
                return Err(err(io::ErrorKind::IsADirectory, path, "is a directory"));
            }
            Some(Node::Symlink(..)) => unreachable!("resolved above"),
            Some(Node::File(f)) => {
                if opts.truncate {
                    let mut d = lock(f);
                    d.data.clear();
                    d.modified = now();
                }
                f.clone()
            }
            None if opts.create || opts.create_new => {
                parent_ok(&nodes, &k)?;
                let f = self.new_file(Vec::new(), opts.mode.unwrap_or(FILE_MODE));
                nodes.insert(k, Node::File(f.clone()));
                f
            }
            None => return Err(not_found(path)),
        };
        Ok(Box::new(MemFile {
            io: self.clone(),
            file,
            path: path.to_path_buf(),
            pos: 0,
            seek_to: None,
            read: opts.read,
            write: writable,
            append: opts.append,
            yielded: false,
        }))
    }

    async fn metadata(&self, path: &Path) -> io::Result<Metadata> {
        self.yield_point().await;
        self.check(LocalOpKind::Metadata, path, None)?;
        self.stat(path, true)
    }

    async fn symlink_metadata(&self, path: &Path) -> io::Result<Metadata> {
        self.yield_point().await;
        self.check(LocalOpKind::SymlinkMetadata, path, None)?;
        self.stat(path, false)
    }

    async fn read_dir(&self, path: &Path) -> io::Result<Vec<DirEntry>> {
        self.yield_point().await;
        self.check(LocalOpKind::ReadDir, path, None)?;
        let k = key(path);
        let nodes = lock(&self.shared.nodes);
        let dir = if is_root(&k) {
            k
        } else {
            no_symlink_parent(&nodes, &k)?;
            let r = resolve(&nodes, &k, path)?;
            match nodes.get(&r) {
                Some(Node::Dir(_)) => r,
                Some(_) => return Err(err(io::ErrorKind::NotADirectory, path, "not a directory")),
                None => return Err(not_found(path)),
            }
        };
        let mut out: Vec<DirEntry> = nodes
            .iter()
            .filter(|(p, _)| p.parent() == Some(dir.as_path()))
            .filter_map(|(p, n)| {
                p.file_name()
                    .map(|name| DirEntry::new(name.to_os_string(), n.kind()))
            })
            .collect();
        out.sort_by(|a, b| {
            a.file_name()
                .as_encoded_bytes()
                .cmp(b.file_name().as_encoded_bytes())
        });
        Ok(out)
    }

    async fn create_dir_all_mode(&self, path: &Path, mode: u32) -> io::Result<()> {
        self.yield_point().await;
        self.check(LocalOpKind::CreateDirMode, path, None)?;
        self.mkdirs(&mut lock(&self.shared.nodes), &key(path), mode)
    }

    fn current_uid(&self) -> Option<u32> {
        *lock(&self.shared.current_uid)
    }

    async fn remove_file(&self, path: &Path) -> io::Result<()> {
        self.yield_point().await;
        self.remove_file_sync(path)
    }

    fn remove_file_sync(&self, path: &Path) -> io::Result<()> {
        self.check(LocalOpKind::Remove, path, None)?;
        let k = key(path);
        let mut nodes = lock(&self.shared.nodes);
        no_symlink_parent(&nodes, &k)?;
        match nodes.get(&k) {
            // `unlink` removes a symlink itself, never its target.
            Some(Node::File(_)) | Some(Node::Symlink(..)) => {
                nodes.remove(&k);
                Ok(())
            }
            Some(Node::Dir(_)) => Err(err(io::ErrorKind::IsADirectory, path, "is a directory")),
            None if is_root(&k) => Err(err(io::ErrorKind::IsADirectory, path, "is a directory")),
            None => Err(not_found(path)),
        }
    }

    async fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.yield_point().await;
        self.check(LocalOpKind::Rename, from, Some(to))?;
        let (kf, kt) = (key(from), key(to));
        let mut nodes = lock(&self.shared.nodes);
        no_symlink_parent(&nodes, &kf)?;
        let Some(src) = nodes.get(&kf).cloned() else {
            return Err(not_found(from));
        };
        parent_ok(&nodes, &kt)?;
        if kf == kt {
            return Ok(());
        }
        match (&src, nodes.get(&kt)) {
            (Node::File(_) | Node::Symlink(..), Some(Node::Dir(_))) => {
                return Err(err(io::ErrorKind::IsADirectory, to, "is a directory"));
            }
            (Node::Dir(_), Some(Node::File(_) | Node::Symlink(..))) => {
                return Err(err(io::ErrorKind::NotADirectory, to, "not a directory"));
            }
            (Node::Dir(_), Some(Node::Dir(_)))
                if nodes.keys().any(|p| p != &kt && p.starts_with(&kt)) =>
            {
                return Err(err(
                    io::ErrorKind::DirectoryNotEmpty,
                    to,
                    "directory not empty",
                ));
            }
            _ => {}
        }
        if matches!(src, Node::Dir(_)) && kt.starts_with(&kf) {
            return Err(err(
                io::ErrorKind::InvalidInput,
                to,
                "cannot move a directory into itself",
            ));
        }
        // Move the node and, for a directory, everything below it.
        let moved: Vec<PathBuf> = nodes
            .keys()
            .filter(|p| p.starts_with(&kf))
            .cloned()
            .collect();
        for p in moved {
            let n = nodes.remove(&p).expect("listed above");
            let rel = p.strip_prefix(&kf).expect("filtered by prefix");
            let dst = if rel.as_os_str().is_empty() {
                kt.clone()
            } else {
                kt.join(rel)
            };
            nodes.insert(dst, n);
        }
        Ok(())
    }

    async fn create_dir_all(&self, path: &Path) -> io::Result<()> {
        self.yield_point().await;
        self.check(LocalOpKind::CreateDir, path, None)?;
        self.mkdirs(&mut lock(&self.shared.nodes), &key(path), DIR_MODE)
    }

    fn read_sync(&self, path: &Path) -> io::Result<Vec<u8>> {
        self.check(LocalOpKind::Open, path, None)?;
        let k = key(path);
        let nodes = lock(&self.shared.nodes);
        no_symlink_parent(&nodes, &k)?;
        let k = resolve(&nodes, &k, path)?;
        match nodes.get(&k) {
            Some(Node::File(f)) => {
                let f = f.clone();
                self.check(LocalOpKind::Read, path, None)?;
                Ok(lock(&f).data.clone())
            }
            Some(Node::Dir(_)) => Err(err(io::ErrorKind::IsADirectory, path, "is a directory")),
            Some(Node::Symlink(..)) => unreachable!("resolved above"),
            None if is_root(&k) => Err(err(io::ErrorKind::IsADirectory, path, "is a directory")),
            None => Err(not_found(path)),
        }
    }

    fn metadata_sync(&self, path: &Path) -> io::Result<Metadata> {
        self.check(LocalOpKind::Metadata, path, None)?;
        self.stat(path, true)
    }
}

/// Returns `Pending` once (waking itself), then `Ready`.
struct YieldOnce(bool);

impl Future for YieldOnce {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if std::mem::replace(&mut self.0, true) {
            Poll::Ready(())
        } else {
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    }
}

/// An open file on a [`MemLocalIo`].
struct MemFile {
    io: MemLocalIo,
    file: FileRef,
    path: PathBuf,
    pos: u64,
    seek_to: Option<u64>,
    read: bool,
    write: bool,
    append: bool,
    /// Whether the yield of the current poll-level operation was taken.
    yielded: bool,
}

impl std::fmt::Debug for MemFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemFile")
            .field("path", &self.path)
            .field("pos", &self.pos)
            .finish_non_exhaustive()
    }
}

impl MemFile {
    /// The poll-level yield point: `Pending` once per operation when
    /// yields are on.
    fn poll_yield(&mut self, cx: &mut Context<'_>) -> Poll<()> {
        if !self.io.shared.yields.load(Ordering::Relaxed) || self.yielded {
            self.yielded = false;
            return Poll::Ready(());
        }
        self.yielded = true;
        cx.waker().wake_by_ref();
        Poll::Pending
    }

    fn bad_fd(&self, what: &str) -> io::Error {
        err(io::ErrorKind::PermissionDenied, &self.path, what)
    }
}

impl AsyncRead for MemFile {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        std::task::ready!(this.poll_yield(cx));
        this.io.check(LocalOpKind::Read, &this.path, None)?;
        if !this.read {
            return Poll::Ready(Err(this.bad_fd("file not opened for reading")));
        }
        let f = lock(&this.file);
        let start = usize::try_from(this.pos)
            .unwrap_or(usize::MAX)
            .min(f.data.len());
        let n = (f.data.len() - start)
            .min(buf.remaining())
            .min(this.io.max_io());
        buf.put_slice(&f.data[start..start + n]);
        drop(f);
        this.pos += n as u64;
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for MemFile {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        std::task::ready!(this.poll_yield(cx));
        this.io.check(LocalOpKind::Write, &this.path, None)?;
        if !this.write {
            return Poll::Ready(Err(this.bad_fd("file not opened for writing")));
        }
        let n = buf.len().min(this.io.max_io());
        let mut f = lock(&this.file);
        if this.append {
            this.pos = f.data.len() as u64;
        }
        let start = usize::try_from(this.pos)
            .map_err(|_| err(io::ErrorKind::InvalidInput, &this.path, "offset too large"))?;
        let end = start + n;
        if f.data.len() < end {
            f.data.resize(end, 0);
        }
        f.data[start..end].copy_from_slice(&buf[..n]);
        f.modified = now();
        drop(f);
        this.pos = end as u64;
        Poll::Ready(Ok(n))
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        std::task::ready!(this.poll_yield(cx));
        this.io.check(LocalOpKind::Flush, &this.path, None)?;
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.poll_flush(cx)
    }
}

impl AsyncSeek for MemFile {
    fn start_seek(self: Pin<&mut Self>, pos: io::SeekFrom) -> io::Result<()> {
        let this = self.get_mut();
        this.io.check(LocalOpKind::Seek, &this.path, None)?;
        let len = lock(&this.file).data.len() as u64;
        let target = match pos {
            io::SeekFrom::Start(o) => Some(o),
            io::SeekFrom::End(d) => len.checked_add_signed(d),
            io::SeekFrom::Current(d) => this.pos.checked_add_signed(d),
        };
        match target {
            Some(t) => {
                this.seek_to = Some(t);
                Ok(())
            }
            None => Err(err(
                io::ErrorKind::InvalidInput,
                &this.path,
                "seek to a negative offset",
            )),
        }
    }

    fn poll_complete(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<u64>> {
        let this = self.get_mut();
        if let Some(t) = this.seek_to.take() {
            this.pos = t;
        }
        Poll::Ready(Ok(this.pos))
    }
}

#[async_trait]
impl LocalFile for MemFile {
    async fn metadata(&self) -> io::Result<Metadata> {
        self.io.yield_point().await;
        self.io.check(LocalOpKind::Metadata, &self.path, None)?;
        let f = lock(&self.file);
        Ok(
            Metadata::new(FileKind::File, f.data.len() as u64, Some(f.modified))
                .with_unix(f.uid, f.mode),
        )
    }

    async fn set_len(&self, len: u64) -> io::Result<()> {
        self.io.yield_point().await;
        self.io.check(LocalOpKind::SetLen, &self.path, None)?;
        if !self.write {
            return Err(self.bad_fd("file not opened for writing"));
        }
        let len = usize::try_from(len)
            .map_err(|_| err(io::ErrorKind::InvalidInput, &self.path, "length too large"))?;
        let mut f = lock(&self.file);
        f.data.resize(len, 0);
        f.modified = now();
        Ok(())
    }

    async fn sync_all(&self) -> io::Result<()> {
        self.io.yield_point().await;
        self.io.check(LocalOpKind::Sync, &self.path, None)
    }
}
