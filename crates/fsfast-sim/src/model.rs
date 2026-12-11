//! `ModelFs`: an independent sequential model of filesystem state, the
//! oracle of docs/DST_PLAN.md section 4.5 (family 1).
//!
//! It is written from the reference behaviour (fsspec's
//! `MemoryFileSystem`, `fsspec/implementations/memory.py`) plus the
//! deliberate, documented differences of fsfast (`fsfast-memory` crate
//! docs: atomic tree moves, publish on flush/close/drop, abort), not from
//! `fsfast-memory`'s code, which is under test. The model is a map from
//! path to content plus a set of explicit directories, with handles and a
//! local disk, parameterised by a [`Profile`] of semantic choices.
//!
//! The model is a value: [`ModelFs::apply`] takes one [`Call`] and returns
//! the [`Outcome`] the system under test must have produced. The
//! linearizability checker (crate::history) clones it to explore orders of
//! concurrent operations.

use std::collections::{BTreeMap, BTreeSet};

use fsfast_core::ErrorKind;

/// Open mode of a write.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Mode {
    /// `wb`.
    Overwrite,
    /// `xb`.
    CreateNew,
    /// `ab`.
    Append,
}

/// A byte range as `cat_file` takes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RangeSpec {
    /// The whole file.
    Full,
    /// `[start, end)`.
    Bounded(u64, u64),
    /// From `start` to the end.
    From(u64),
    /// The last `n` bytes.
    Suffix(u64),
}

impl RangeSpec {
    /// Resolve against `size`, clamping (same rules as fsspec slices with
    /// non-negative bounds).
    pub fn resolve(self, size: u64) -> (u64, u64) {
        match self {
            RangeSpec::Full => (0, size),
            RangeSpec::Bounded(s, e) => {
                let s = s.min(size);
                (s, e.min(size).max(s))
            }
            RangeSpec::From(s) => (s.min(size), size),
            RangeSpec::Suffix(n) => (size.saturating_sub(n), size),
        }
    }
}

/// One operation, as the workload issues it and the model consumes it.
/// Handle ids are assigned by the workload and are unique per world.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Call {
    Info(String),
    Exists(String),
    Ls(String),
    Find {
        path: String,
        maxdepth: Option<usize>,
        withdirs: bool,
    },
    Cat {
        path: String,
        range: RangeSpec,
    },
    CatRanges {
        path: String,
        ranges: Vec<(u64, u64)>,
    },
    Pipe {
        path: String,
        data: Vec<u8>,
        mode: Mode,
    },
    Rm(String),
    RmMany(Vec<String>),
    Mkdir {
        path: String,
        parents: bool,
    },
    Makedirs {
        path: String,
        exist_ok: bool,
    },
    Rmdir(String),
    Cp {
        src: String,
        dst: String,
    },
    Mv {
        src: String,
        dst: String,
    },
    Touch {
        path: String,
        truncate: bool,
    },
    OpenRead {
        path: String,
        h: u64,
    },
    ReadAt {
        h: u64,
        off: u64,
        len: u64,
    },
    /// `read_at` calls issued concurrently on one handle (or one
    /// `read_ranges` call): ranges as `(offset, len)`.
    ReadMany {
        h: u64,
        ranges: Vec<(u64, u64)>,
    },
    CloseRead {
        h: u64,
    },
    OpenWrite {
        path: String,
        mode: Mode,
        h: u64,
    },
    Write {
        h: u64,
        data: Vec<u8>,
    },
    Flush {
        h: u64,
    },
    Close {
        h: u64,
    },
    Abort {
        h: u64,
    },
    /// Dropping a write handle without close or abort.
    Drop {
        h: u64,
    },
    /// Upload a local file (core's default `put_file`).
    Put {
        local: String,
        remote: String,
        mode: Mode,
    },
    /// Download to a local file (core's default `get_file`).
    Get {
        remote: String,
        local: String,
    },
    /// The driver sets a local file's content directly.
    LocalSet {
        local: String,
        data: Vec<u8>,
    },
    /// Observe the whole state (`info` and `cat_file` of every path of
    /// the universe, `find("", withdirs)`, the local files).
    Snapshot {
        universe: Vec<String>,
    },
}

impl Call {
    /// Whether the call never changes the model, whatever the state.
    pub fn is_read_only(&self) -> bool {
        matches!(
            self,
            Call::Info(_)
                | Call::Exists(_)
                | Call::Ls(_)
                | Call::Find { .. }
                | Call::Cat { .. }
                | Call::CatRanges { .. }
                | Call::ReadAt { .. }
                | Call::ReadMany { .. }
                | Call::Snapshot { .. }
        )
    }

    /// Short name of the operation kind (statistics, reports).
    pub fn kind(&self) -> &'static str {
        match self {
            Call::Info(_) => "info",
            Call::Exists(_) => "exists",
            Call::Ls(_) => "ls",
            Call::Find { .. } => "find",
            Call::Cat { .. } => "cat_file",
            Call::CatRanges { .. } => "cat_ranges",
            Call::Pipe { .. } => "pipe_file",
            Call::Rm(_) => "rm_file",
            Call::RmMany(_) => "rm_files",
            Call::Mkdir { .. } => "mkdir",
            Call::Makedirs { .. } => "makedirs",
            Call::Rmdir(_) => "rmdir",
            Call::Cp { .. } => "cp_file",
            Call::Mv { .. } => "mv_file",
            Call::Touch { .. } => "touch",
            Call::OpenRead { .. } => "open_read",
            Call::ReadAt { .. } => "read_at",
            Call::ReadMany { .. } => "read_many",
            Call::CloseRead { .. } => "close_read",
            Call::OpenWrite { .. } => "open_write",
            Call::Write { .. } => "write",
            Call::Flush { .. } => "flush",
            Call::Close { .. } => "close",
            Call::Abort { .. } => "abort",
            Call::Drop { .. } => "drop",
            Call::Put { .. } => "put_file",
            Call::Get { .. } => "get_file",
            Call::LocalSet { .. } => "local_set",
            Call::Snapshot { .. } => "snapshot",
        }
    }
}

/// One listing entry as compared: name, directory or file, size.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Entry {
    /// Path.
    pub name: String,
    /// Directory (else file).
    pub dir: bool,
    /// Size (0 for directories).
    pub size: u64,
}

impl Entry {
    fn file(name: &str, size: usize) -> Self {
        Entry {
            name: name.to_owned(),
            dir: false,
            size: size as u64,
        }
    }

    fn dir(name: &str) -> Self {
        Entry {
            name: name.to_owned(),
            dir: true,
            size: 0,
        }
    }
}

/// The whole observable state.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Snapshot {
    /// `(info, cat_file)` outcome per universe path.
    pub paths: Vec<(String, Outcome, Outcome)>,
    /// `find("", withdirs=True)`.
    pub find: Outcome,
    /// Local files and their content.
    pub local: BTreeMap<String, Vec<u8>>,
}

/// What an operation returned, normalised for comparison (error kinds only,
/// no timestamps or version tokens).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Outcome {
    Unit,
    Bool(bool),
    Info(Entry),
    List(Vec<Entry>),
    Data(Vec<u8>),
    DataVec(Vec<Vec<u8>>),
    Multi(Vec<Result<(), ErrorKind>>),
    /// A read handle opened on a file of this size.
    Opened(u64),
    Err(ErrorKind),
    Snapshot(Box<Snapshot>),
    /// The model has no such handle (never equal to a real outcome: the
    /// order being explored is impossible).
    NoHandle,
}

impl Outcome {
    /// Whether this is an error outcome.
    pub fn is_err(&self) -> bool {
        matches!(self, Outcome::Err(_) | Outcome::NoHandle)
    }
}

/// Semantic choices that differ between backends (section 4.5). Only the
/// values of [`Profile::MEMORY`] are exercised in Phase 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Profile {
    /// The file exists (empty, or unchanged for append) as soon as a write
    /// handle is opened.
    pub exists_at_open: bool,
    /// Dropping a write handle publishes its data (else it aborts).
    pub drop_publishes: bool,
    /// `flush` publishes the data written so far.
    pub flush_publishes: bool,
    /// A publish is dropped (silently) when the entry was replaced or
    /// deleted since the handle's last publish.
    pub stale_publish_dropped: bool,
    /// A publish whose entry was changed since the handle's last publish,
    /// but is still the same file object (another handle or an appending
    /// `pipe_file` wrote to it; not replaced or deleted), appends the
    /// handle's unpublished bytes at the file's current end instead of
    /// being dropped: fsspec's handles on one path share one `MemoryFile`
    /// (F-p1-008, `fsfast-memory` `Inner::commit_append`).
    pub shared_file_merges: bool,
    /// `mv` of a directory moves the tree in one step.
    pub atomic_move: bool,
}

impl Profile {
    /// fsspec memory semantics with fsfast-memory's documented choices.
    pub const MEMORY: Profile = Profile {
        exists_at_open: true,
        drop_publishes: true,
        flush_publishes: true,
        stale_publish_dropped: true,
        shared_file_merges: true,
        atomic_move: true,
    };
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct FileE {
    data: Vec<u8>,
    version: u64,
    /// The file object (fsspec's `MemoryFile` instance): the version it was
    /// created with. Kept by publishes and appends, new when the path is
    /// replaced ([`Profile::shared_file_merges`]).
    identity: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum WState {
    Open,
    Closed,
    Aborted,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct WriteH {
    path: String,
    version: u64,
    /// [`FileE::identity`] of the file this handle writes to.
    identity: u64,
    restore: Option<FileE>,
    published: Vec<u8>,
    pending: Vec<u8>,
    state: WState,
}

/// The model state.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ModelFs {
    profile: Profile,
    files: BTreeMap<String, FileE>,
    /// Explicit directories; always contains the root `""`.
    dirs: BTreeSet<String>,
    next_version: u64,
    reads: BTreeMap<u64, Vec<u8>>,
    writes: BTreeMap<u64, WriteH>,
    local: BTreeMap<String, Vec<u8>>,
}

impl ModelFs {
    /// Hash the state up to renaming of version tokens. Versions only
    /// matter by equality (is this write handle's file still the one it
    /// opened?), so two states that differ only in which numbers were
    /// handed out are the same state; the raw numbers depend on the order
    /// in which commuting operations were applied, and hashing them would
    /// defeat the linearizability checker's memoisation.
    pub fn state_hash<H: std::hash::Hasher>(&self, h: &mut H) {
        use std::hash::Hash;
        let mut canon: BTreeMap<u64, u64> = BTreeMap::new();
        let mut c = |v: u64| {
            let n = canon.len() as u64;
            *canon.entry(v).or_insert(n)
        };
        self.profile.hash(h);
        self.dirs.hash(h);
        self.reads.hash(h);
        self.local.hash(h);
        for (p, f) in &self.files {
            p.hash(h);
            f.data.hash(h);
            c(f.version).hash(h);
            c(f.identity).hash(h);
        }
        0xffu8.hash(h);
        for (id, w) in &self.writes {
            id.hash(h);
            w.path.hash(h);
            c(w.version).hash(h);
            c(w.identity).hash(h);
            match &w.restore {
                Some(f) => {
                    1u8.hash(h);
                    f.data.hash(h);
                    c(f.version).hash(h);
                    c(f.identity).hash(h);
                }
                None => 0u8.hash(h),
            }
            w.published.hash(h);
            w.pending.hash(h);
            w.state.hash(h);
        }
    }
}

/// fsspec `MemoryFileSystem._strip_protocol` for strings.
pub fn strip(path: &str) -> String {
    let p = path.strip_prefix("memory://").unwrap_or(path);
    if p.contains("::") || p.contains("://") {
        return p.trim_end_matches('/').to_owned();
    }
    let t = p.trim_matches('/');
    if t.is_empty() {
        String::new()
    } else {
        format!("/{t}")
    }
}

/// fsspec `AbstractFileSystem._parent` with root marker `/`.
fn parent(path: &str) -> String {
    let p = strip(path);
    match p.rsplit_once('/') {
        Some((head, _)) => format!("/{}", head.trim_start_matches('/')),
        None => "/".to_owned(),
    }
}

fn err<T>(k: ErrorKind) -> Result<T, ErrorKind> {
    Err(k)
}

impl ModelFs {
    /// An empty filesystem (only the root directory) and an empty local
    /// disk.
    pub fn new(profile: Profile) -> Self {
        ModelFs {
            profile,
            files: BTreeMap::new(),
            dirs: BTreeSet::from([String::new()]),
            next_version: 1,
            reads: BTreeMap::new(),
            writes: BTreeMap::new(),
            local: BTreeMap::new(),
        }
    }

    fn version(&mut self) -> u64 {
        let v = self.next_version;
        self.next_version += 1;
        v
    }

    fn new_file(&mut self, data: Vec<u8>) -> FileE {
        let version = self.version();
        FileE {
            data,
            version,
            identity: version,
        }
    }

    fn has_descendant(&self, p: &str) -> bool {
        let prefix = format!("{p}/");
        self.files.keys().any(|k| k.starts_with(&prefix))
            || self.dirs.iter().any(|k| k.starts_with(&prefix))
    }

    fn is_dir(&self, p: &str) -> bool {
        self.dirs.contains(p) || self.has_descendant(p)
    }

    fn is_file(&self, p: &str) -> bool {
        self.files.contains_key(p)
    }

    fn exists(&self, p: &str) -> bool {
        self.is_dir(p) || self.is_file(p)
    }

    fn info(&self, p: &str) -> Result<Entry, ErrorKind> {
        if self.is_dir(p) {
            Ok(Entry::dir(p))
        } else if let Some(f) = self.files.get(p) {
            Ok(Entry::file(p, f.data.len()))
        } else {
            err(ErrorKind::NotFound)
        }
    }

    fn ls(&self, p: &str) -> Result<Vec<Entry>, ErrorKind> {
        if let Some(f) = self.files.get(p) {
            return Ok(vec![Entry::file(p, f.data.len())]);
        }
        let starter = format!("{p}/");
        let mut files = Vec::new();
        let mut dirs = BTreeSet::new();
        for (k, f) in &self.files {
            if let Some(rest) = k.strip_prefix(&starter) {
                match rest.split_once('/') {
                    None => files.push(Entry::file(k, f.data.len())),
                    Some((child, _)) => {
                        dirs.insert(format!("{starter}{child}"));
                    }
                }
            }
        }
        for d in &self.dirs {
            if let Some(rest) = d.strip_prefix(&starter) {
                let child = rest.split_once('/').map_or(rest, |(c, _)| c);
                dirs.insert(format!("{starter}{child}"));
            }
        }
        if files.is_empty() && dirs.is_empty() {
            return if self.dirs.contains(p) {
                Ok(Vec::new())
            } else {
                err(ErrorKind::NotFound)
            };
        }
        let mut out = files;
        out.extend(dirs.iter().map(|d| Entry::dir(d)));
        // Sorted by name; a file sorts before a directory of the same name.
        out.sort_by(|a, b| (&a.name, a.dir).cmp(&(&b.name, b.dir)));
        Ok(out)
    }

    fn find(
        &self,
        p: &str,
        maxdepth: Option<usize>,
        withdirs: bool,
    ) -> Result<Vec<Entry>, ErrorKind> {
        if maxdepth == Some(0) {
            return err(ErrorKind::InvalidInput);
        }
        if let Some(f) = self.files.get(p) {
            return Ok(vec![Entry::file(p, f.data.len())]);
        }
        let prefix = if p.is_empty() {
            "/".to_owned()
        } else {
            format!("{p}/")
        };
        let within = |rel: &str| maxdepth.is_none_or(|m| rel.matches('/').count() < m);
        let mut out: BTreeMap<String, Entry> = BTreeMap::new();
        let mut dirs: BTreeMap<String, Entry> = BTreeMap::new();
        let add_ancestors = |name: &str, dirs: &mut BTreeMap<String, Entry>| {
            let mut idx = name.rfind('/');
            while let Some(i) = idx {
                if i <= p.len() {
                    break;
                }
                let par = &name[..i];
                if dirs.contains_key(par) {
                    break;
                }
                if within(&par[prefix.len()..]) {
                    dirs.insert(par.to_owned(), Entry::dir(par));
                }
                idx = par.rfind('/');
            }
        };
        for (k, f) in &self.files {
            let Some(rel) = k.strip_prefix(&prefix) else {
                continue;
            };
            if withdirs {
                add_ancestors(k, &mut dirs);
            }
            if within(rel) {
                out.insert(k.clone(), Entry::file(k, f.data.len()));
            }
        }
        if withdirs {
            for d in &self.dirs {
                if !d.is_empty() && d.starts_with(&prefix) {
                    add_ancestors(&format!("{d}/"), &mut dirs);
                }
            }
            out.extend(dirs);
            if !p.is_empty() && self.is_dir(p) {
                out.insert(p.to_owned(), self.info(p)?);
            }
        }
        Ok(out.into_values().collect())
    }

    /// fsspec `_open`'s refusal of any path below a file: `FileExistsError`.
    fn check_no_file_ancestor(&self, p: &str) -> Result<(), ErrorKind> {
        let mut cur = p.to_owned();
        while cur.len() > 1 {
            cur = parent(&cur);
            if self.is_file(&strip(&cur)) {
                return err(ErrorKind::AlreadyExists);
            }
        }
        Ok(())
    }

    fn check_write(&self, p: &str, mode: Mode) -> Result<(), ErrorKind> {
        if mode == Mode::CreateNew && self.exists(p) {
            return err(ErrorKind::AlreadyExists);
        }
        if self.dirs.contains(p) {
            return err(ErrorKind::IsADirectory);
        }
        self.check_no_file_ancestor(p)
    }

    fn pipe(&mut self, p: &str, data: Vec<u8>, mode: Mode) -> Result<(), ErrorKind> {
        self.check_write(p, mode)?;
        if mode == Mode::Append && self.files.contains_key(p) {
            if !data.is_empty() {
                let v = self.version();
                let f = self.files.get_mut(p).expect("checked");
                f.data.extend_from_slice(&data);
                f.version = v;
            }
            return Ok(());
        }
        let f = self.new_file(data);
        self.files.insert(p.to_owned(), f);
        Ok(())
    }

    fn mkdir(&mut self, p: &str, parents: bool) -> Result<(), ErrorKind> {
        if self.files.contains_key(p) || self.dirs.contains(p) {
            return err(ErrorKind::AlreadyExists);
        }
        let par = parent(p);
        let par_nonroot = !par.trim_matches('/').is_empty();
        if par_nonroot && self.is_file(&strip(&par)) {
            return err(ErrorKind::NotADirectory);
        }
        if parents && par_nonroot {
            match self.mkdir(&strip(&par), true) {
                Err(ErrorKind::AlreadyExists) | Ok(()) => {}
                Err(e) => return Err(e),
            }
        }
        if !p.is_empty() {
            self.dirs.insert(p.to_owned());
        }
        Ok(())
    }

    fn rmdir(&mut self, p: &str) -> Result<(), ErrorKind> {
        if p.is_empty() {
            return Ok(());
        }
        if !self.dirs.contains(p) {
            return err(ErrorKind::NotFound);
        }
        if self.is_file(p) || self.has_descendant(p) {
            return err(ErrorKind::DirectoryNotEmpty);
        }
        self.dirs.remove(p);
        Ok(())
    }

    fn rm(&mut self, p: &str) -> Result<(), ErrorKind> {
        match self.files.remove(p) {
            Some(_) => Ok(()),
            None => err(ErrorKind::NotFound),
        }
    }

    fn cp(&mut self, s: &str, d: &str) -> Result<(), ErrorKind> {
        if let Some(f) = self.files.get(s) {
            let data = f.data.clone();
            let f = self.new_file(data);
            self.files.insert(d.to_owned(), f);
            Ok(())
        } else if self.is_dir(s) {
            self.dirs.insert(d.to_owned());
            Ok(())
        } else {
            err(ErrorKind::NotFound)
        }
    }

    fn mv(&mut self, s: &str, d: &str) -> Result<(), ErrorKind> {
        if s == d {
            return Ok(());
        }
        if self.is_file(s) {
            if self.is_dir(d) {
                return err(ErrorKind::IsADirectory);
            }
            let f = self.files.remove(s).expect("checked");
            let f = self.new_file(f.data);
            self.files.insert(d.to_owned(), f);
            return Ok(());
        }
        if !self.is_dir(s) {
            return err(ErrorKind::NotFound);
        }
        if s.is_empty() || d.starts_with(&format!("{s}/")) {
            return err(ErrorKind::InvalidInput);
        }
        if self.is_file(d) {
            return err(ErrorKind::NotADirectory);
        }
        if self.has_descendant(d) {
            return err(ErrorKind::DirectoryNotEmpty);
        }
        debug_assert!(self.profile.atomic_move);
        let prefix = format!("{s}/");
        let rebase = |k: &str| format!("{d}{}", &k[s.len()..]);
        let moved: Vec<String> = self
            .files
            .keys()
            .filter(|k| k.starts_with(&prefix))
            .cloned()
            .collect();
        // Every directory of the moved tree (explicit, or implied by a
        // moved file or directory) becomes an explicit one at the target.
        let mut tree_dirs: BTreeSet<String> = self
            .dirs
            .iter()
            .filter(|k| k.starts_with(&prefix))
            .cloned()
            .collect();
        for k in moved.iter().chain(tree_dirs.clone().iter()) {
            let mut cur = k.as_str();
            while let Some(i) = cur.rfind('/') {
                if i <= s.len() {
                    break;
                }
                cur = &cur[..i];
                tree_dirs.insert(cur.to_owned());
            }
        }
        for k in moved {
            let f = self.files.remove(&k).expect("listed");
            let f = self.new_file(f.data);
            self.files.insert(rebase(&k), f);
        }
        for k in &tree_dirs {
            self.dirs.remove(k);
        }
        for k in &tree_dirs {
            self.dirs.insert(rebase(k));
        }
        self.dirs.remove(s);
        self.dirs.insert(d.to_owned());
        Ok(())
    }

    fn open_write(&mut self, p: &str, mode: Mode) -> Result<WriteH, ErrorKind> {
        self.check_write(p, mode)?;
        if mode == Mode::Append
            && let Some(f) = self.files.get(p)
        {
            return Ok(WriteH {
                path: p.to_owned(),
                version: f.version,
                identity: f.identity,
                restore: Some(f.clone()),
                published: f.data.clone(),
                pending: Vec::new(),
                state: WState::Open,
            });
        }
        let f = self.new_file(Vec::new());
        let version = f.version;
        if self.profile.exists_at_open {
            self.files.insert(p.to_owned(), f);
        }
        Ok(WriteH {
            path: p.to_owned(),
            version,
            identity: version,
            restore: None,
            published: Vec::new(),
            pending: Vec::new(),
            state: WState::Open,
        })
    }

    /// Publish a write handle's pending data: the entry gets
    /// published + pending, provided it is still the entry the handle owns.
    fn publish(&mut self, h: u64) {
        let Some(w) = self.writes.get(&h) else {
            return;
        };
        if w.pending.is_empty() {
            return;
        }
        let v = self.version();
        let merges = self.profile.shared_file_merges;
        let w = self.writes.get_mut(&h).expect("checked");
        let pending = std::mem::take(&mut w.pending);
        let mut data = std::mem::take(&mut w.published);
        data.extend_from_slice(&pending);
        w.published = data.clone();
        let cur = self.files.get(&w.path);
        let owned = cur.is_some_and(|f| f.version == w.version);
        if owned || !self.profile.stale_publish_dropped {
            let identity = cur.map_or(w.identity, |f| f.identity);
            self.files.insert(
                w.path.clone(),
                FileE {
                    data,
                    version: v,
                    identity,
                },
            );
            w.version = v;
        } else if merges
            && let Some(f) = cur
            && f.identity == w.identity
        {
            // Another writer changed the same file object: append this
            // handle's new bytes at its current end and continue from the
            // merged content. Abort now only undoes this append.
            let prior = f.clone();
            let mut merged = f.data.clone();
            merged.extend_from_slice(&pending);
            w.published = merged.clone();
            w.version = v;
            w.restore = Some(prior);
            self.files.insert(
                w.path.clone(),
                FileE {
                    data: merged,
                    version: v,
                    identity: w.identity,
                },
            );
        }
    }

    fn abort(&mut self, h: u64) {
        let Some(w) = self.writes.get_mut(&h) else {
            return;
        };
        if w.state != WState::Open {
            return;
        }
        w.state = WState::Aborted;
        w.pending.clear();
        let (path, version, restore) = (w.path.clone(), w.version, w.restore.take());
        if self.files.get(&path).map(|f| f.version) == Some(version) {
            match restore {
                Some(orig) => {
                    self.files.insert(path, orig);
                }
                None => {
                    self.files.remove(&path);
                }
            }
        }
    }

    fn snapshot(&self, universe: &[String]) -> Snapshot {
        let paths = universe
            .iter()
            .map(|p| {
                let p = strip(p);
                let info = match self.info(&p) {
                    Ok(e) => Outcome::Info(e),
                    Err(k) => Outcome::Err(k),
                };
                let cat = match self.files.get(&p) {
                    Some(f) => Outcome::Data(f.data.clone()),
                    None => Outcome::Err(ErrorKind::NotFound),
                };
                (p, info, cat)
            })
            .collect();
        let find = match self.find("", None, true) {
            Ok(v) => Outcome::List(v),
            Err(k) => Outcome::Err(k),
        };
        Snapshot {
            paths,
            find,
            local: self.local.clone(),
        }
    }

    /// Apply `call` and return what the system must have answered.
    pub fn apply(&mut self, call: &Call) -> Outcome {
        fn unit(r: Result<(), ErrorKind>) -> Outcome {
            match r {
                Ok(()) => Outcome::Unit,
                Err(k) => Outcome::Err(k),
            }
        }
        match call {
            Call::Info(p) => match self.info(&strip(p)) {
                Ok(e) => Outcome::Info(e),
                Err(k) => Outcome::Err(k),
            },
            Call::Exists(p) => Outcome::Bool(self.exists(&strip(p))),
            Call::Ls(p) => match self.ls(&strip(p)) {
                Ok(v) => Outcome::List(v),
                Err(k) => Outcome::Err(k),
            },
            Call::Find {
                path,
                maxdepth,
                withdirs,
            } => match self.find(&strip(path), *maxdepth, *withdirs) {
                Ok(v) => Outcome::List(v),
                Err(k) => Outcome::Err(k),
            },
            Call::Cat { path, range } => match self.files.get(&strip(path)) {
                Some(f) => {
                    let (s, e) = range.resolve(f.data.len() as u64);
                    Outcome::Data(f.data[s as usize..e as usize].to_vec())
                }
                None => Outcome::Err(ErrorKind::NotFound),
            },
            Call::CatRanges { path, ranges } => match self.files.get(&strip(path)) {
                Some(f) => Outcome::DataVec(
                    ranges
                        .iter()
                        .map(|(s, e)| {
                            let (s, e) = RangeSpec::Bounded(*s, *e).resolve(f.data.len() as u64);
                            f.data[s as usize..e as usize].to_vec()
                        })
                        .collect(),
                ),
                None => Outcome::Err(ErrorKind::NotFound),
            },
            Call::Pipe { path, data, mode } => unit(self.pipe(&strip(path), data.clone(), *mode)),
            Call::Rm(p) => unit(self.rm(&strip(p))),
            Call::RmMany(ps) => Outcome::Multi(ps.iter().map(|p| self.rm(&strip(p))).collect()),
            Call::Mkdir { path, parents } => unit(self.mkdir(&strip(path), *parents)),
            Call::Makedirs { path, exist_ok } => match self.mkdir(&strip(path), true) {
                Err(ErrorKind::AlreadyExists) if *exist_ok => Outcome::Unit,
                r => unit(r),
            },
            Call::Rmdir(p) => unit(self.rmdir(&strip(p))),
            Call::Cp { src, dst } => unit(self.cp(&strip(src), &strip(dst))),
            Call::Mv { src, dst } => unit(self.mv(&strip(src), &strip(dst))),
            Call::Touch { path, truncate } => {
                let p = strip(path);
                if !*truncate && self.exists(&p) {
                    Outcome::Err(ErrorKind::Unsupported)
                } else {
                    unit(self.pipe(&p, Vec::new(), Mode::Overwrite))
                }
            }
            Call::OpenRead { path, h } => {
                let p = strip(path);
                if self.dirs.contains(&p) {
                    return Outcome::Err(ErrorKind::IsADirectory);
                }
                if let Err(k) = self.check_no_file_ancestor(&p) {
                    return Outcome::Err(k);
                }
                match self.files.get(&p) {
                    Some(f) => {
                        let data = f.data.clone();
                        let n = data.len() as u64;
                        self.reads.insert(*h, data);
                        Outcome::Opened(n)
                    }
                    None => Outcome::Err(ErrorKind::NotFound),
                }
            }
            Call::ReadAt { h, off, len } => match self.reads.get(h) {
                Some(d) => {
                    let (s, e) =
                        RangeSpec::Bounded(*off, off.saturating_add(*len)).resolve(d.len() as u64);
                    Outcome::Data(d[s as usize..e as usize].to_vec())
                }
                None => Outcome::NoHandle,
            },
            Call::ReadMany { h, ranges } => match self.reads.get(h) {
                Some(d) => Outcome::DataVec(
                    ranges
                        .iter()
                        .map(|(off, len)| {
                            let (s, e) = RangeSpec::Bounded(*off, off.saturating_add(*len))
                                .resolve(d.len() as u64);
                            d[s as usize..e as usize].to_vec()
                        })
                        .collect(),
                ),
                None => Outcome::NoHandle,
            },
            Call::CloseRead { h } => match self.reads.remove(h) {
                Some(_) => Outcome::Unit,
                None => Outcome::NoHandle,
            },
            Call::OpenWrite { path, mode, h } => match self.open_write(&strip(path), *mode) {
                Ok(w) => {
                    self.writes.insert(*h, w);
                    Outcome::Unit
                }
                Err(k) => Outcome::Err(k),
            },
            Call::Write { h, data } => match self.writes.get_mut(h) {
                None => Outcome::NoHandle,
                Some(w) if w.state != WState::Open => Outcome::Err(ErrorKind::InvalidInput),
                Some(w) => {
                    w.pending.extend_from_slice(data);
                    Outcome::Unit
                }
            },
            Call::Flush { h } => match self.writes.get(h).map(|w| w.state) {
                None => Outcome::NoHandle,
                Some(WState::Open) => {
                    if self.profile.flush_publishes {
                        self.publish(*h);
                    }
                    Outcome::Unit
                }
                Some(_) => Outcome::Err(ErrorKind::InvalidInput),
            },
            Call::Close { h } => match self.writes.get(h).map(|w| w.state) {
                None => Outcome::NoHandle,
                Some(WState::Closed) => Outcome::Unit,
                Some(WState::Aborted) => Outcome::Err(ErrorKind::InvalidInput),
                Some(WState::Open) => {
                    self.publish(*h);
                    if let Some(w) = self.writes.get_mut(h) {
                        w.state = WState::Closed;
                    }
                    Outcome::Unit
                }
            },
            Call::Abort { h } => {
                if !self.writes.contains_key(h) {
                    return Outcome::NoHandle;
                }
                self.abort(*h);
                Outcome::Unit
            }
            Call::Drop { h } => {
                match self.writes.get(h).map(|w| w.state) {
                    None => return Outcome::NoHandle,
                    Some(WState::Open) => {
                        if self.profile.drop_publishes {
                            self.publish(*h);
                        } else {
                            self.abort(*h);
                        }
                    }
                    Some(_) => {}
                }
                self.writes.remove(h);
                Outcome::Unit
            }
            Call::Put {
                local,
                remote,
                mode,
            } => {
                let Some(data) = self.local.get(local).cloned() else {
                    return Outcome::Err(ErrorKind::NotFound);
                };
                let p = strip(remote);
                // open_write, write everything, close.
                match self.open_write(&p, *mode) {
                    Err(k) => Outcome::Err(k),
                    Ok(mut w) => {
                        w.pending = data;
                        let h = u64::MAX;
                        self.writes.insert(h, w);
                        self.publish(h);
                        self.writes.remove(&h);
                        Outcome::Unit
                    }
                }
            }
            Call::Get { remote, local } => {
                let p = strip(remote);
                if self.dirs.contains(&p) {
                    return Outcome::Err(ErrorKind::IsADirectory);
                }
                if let Err(k) = self.check_no_file_ancestor(&p) {
                    return Outcome::Err(k);
                }
                match self.files.get(&p) {
                    Some(f) => {
                        self.local.insert(local.clone(), f.data.clone());
                        Outcome::Unit
                    }
                    None => Outcome::Err(ErrorKind::NotFound),
                }
            }
            Call::LocalSet { local, data } => {
                self.local.insert(local.clone(), data.clone());
                Outcome::Unit
            }
            Call::Snapshot { universe } => Outcome::Snapshot(Box::new(self.snapshot(universe))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m() -> ModelFs {
        ModelFs::new(Profile::MEMORY)
    }

    fn pipe(fs: &mut ModelFs, p: &str, d: &[u8]) {
        assert_eq!(
            fs.apply(&Call::Pipe {
                path: p.into(),
                data: d.to_vec(),
                mode: Mode::Overwrite
            }),
            Outcome::Unit
        );
    }

    fn names(o: Outcome) -> Vec<(String, bool)> {
        match o {
            Outcome::List(v) => v.into_iter().map(|e| (e.name, e.dir)).collect(),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn strip_and_parent_follow_fsspec() {
        assert_eq!(strip("a/b/"), "/a/b");
        assert_eq!(strip("memory://x"), "/x");
        assert_eq!(strip("/"), "");
        assert_eq!(parent("/a/b"), "/a");
        assert_eq!(parent("/a"), "/");
        assert_eq!(parent(""), "/");
    }

    #[test]
    fn listing_and_info() {
        let mut fs = m();
        pipe(&mut fs, "/a/b/c", b"x");
        pipe(&mut fs, "/a/f", b"yy");
        assert_eq!(
            fs.apply(&Call::Info("/a".into())),
            Outcome::Info(Entry::dir("/a"))
        );
        assert_eq!(
            names(fs.apply(&Call::Ls("/a".into()))),
            vec![("/a/b".into(), true), ("/a/f".into(), false)]
        );
        assert_eq!(
            names(fs.apply(&Call::Find {
                path: "".into(),
                maxdepth: None,
                withdirs: true
            })),
            vec![
                ("/a".into(), true),
                ("/a/b".into(), true),
                ("/a/b/c".into(), false),
                ("/a/f".into(), false)
            ]
        );
        assert_eq!(
            fs.apply(&Call::Ls("/zz".into())),
            Outcome::Err(ErrorKind::NotFound)
        );
        // A file shadowed by a directory of the same name.
        pipe(&mut fs, "/a/b", b"!");
        assert_eq!(
            fs.apply(&Call::Info("/a/b".into())),
            Outcome::Info(Entry::dir("/a/b"))
        );
        assert_eq!(
            names(fs.apply(&Call::Ls("/a".into()))),
            vec![
                ("/a/b".into(), false),
                ("/a/b".into(), true),
                ("/a/f".into(), false)
            ]
        );
    }

    #[test]
    fn write_handles_publish_and_go_stale() {
        let mut fs = m();
        assert_eq!(
            fs.apply(&Call::OpenWrite {
                path: "/w".into(),
                mode: Mode::Overwrite,
                h: 1
            }),
            Outcome::Unit
        );
        assert_eq!(
            fs.apply(&Call::Info("/w".into())),
            Outcome::Info(Entry::file("/w", 0))
        );
        fs.apply(&Call::Write {
            h: 1,
            data: b"ab".to_vec(),
        });
        assert_eq!(
            fs.apply(&Call::Info("/w".into())),
            Outcome::Info(Entry::file("/w", 0))
        );
        fs.apply(&Call::Flush { h: 1 });
        assert_eq!(
            fs.apply(&Call::Info("/w".into())),
            Outcome::Info(Entry::file("/w", 2))
        );
        // Replaced meanwhile: later publishes are dropped.
        pipe(&mut fs, "/w", b"other");
        fs.apply(&Call::Write {
            h: 1,
            data: b"cd".to_vec(),
        });
        assert_eq!(fs.apply(&Call::Close { h: 1 }), Outcome::Unit);
        assert_eq!(
            fs.apply(&Call::Cat {
                path: "/w".into(),
                range: RangeSpec::Full
            }),
            Outcome::Data(b"other".to_vec())
        );
        assert_eq!(
            fs.apply(&Call::Write {
                h: 1,
                data: vec![1]
            }),
            Outcome::Err(ErrorKind::InvalidInput)
        );
        // Abort restores an appended-to file.
        fs.apply(&Call::OpenWrite {
            path: "/w".into(),
            mode: Mode::Append,
            h: 2,
        });
        fs.apply(&Call::Write {
            h: 2,
            data: b"++".to_vec(),
        });
        fs.apply(&Call::Flush { h: 2 });
        fs.apply(&Call::Abort { h: 2 });
        assert_eq!(
            fs.apply(&Call::Cat {
                path: "/w".into(),
                range: RangeSpec::Full
            }),
            Outcome::Data(b"other".to_vec())
        );
        assert_eq!(
            fs.apply(&Call::Close { h: 2 }),
            Outcome::Err(ErrorKind::InvalidInput)
        );
    }

    /// F-p1-008 (`fsfast-memory` `commit_append`): a handle whose file was
    /// written by another writer, but not replaced, appends its new bytes
    /// at the current end instead of dropping them.
    #[test]
    fn handles_on_one_file_object_merge() {
        let cat = |fs: &mut ModelFs| {
            fs.apply(&Call::Cat {
                path: "/w".into(),
                range: RangeSpec::Full,
            })
        };
        // An overwrite handle, then an appending pipe to the same file
        // object, then the handle's drop (the memory-world seed
        // 0xe929762502e8dc1d, shrunk).
        let mut fs = m();
        fs.apply(&Call::OpenWrite {
            path: "/w".into(),
            mode: Mode::Overwrite,
            h: 1,
        });
        assert_eq!(
            fs.apply(&Call::Pipe {
                path: "/w".into(),
                data: b"AB".to_vec(),
                mode: Mode::Append,
            }),
            Outcome::Unit
        );
        fs.apply(&Call::Write {
            h: 1,
            data: b"cd".to_vec(),
        });
        fs.apply(&Call::Drop { h: 1 });
        assert_eq!(cat(&mut fs), Outcome::Data(b"ABcd".to_vec()));
        // Two appenders: both appends are kept, in publish order; abort
        // after a merge only undoes the aborting handle's own append.
        let mut fs = m();
        pipe(&mut fs, "/w", b"base");
        for h in [1, 2] {
            fs.apply(&Call::OpenWrite {
                path: "/w".into(),
                mode: Mode::Append,
                h,
            });
        }
        fs.apply(&Call::Write {
            h: 1,
            data: b"A".to_vec(),
        });
        fs.apply(&Call::Write {
            h: 2,
            data: b"B".to_vec(),
        });
        assert_eq!(fs.apply(&Call::Close { h: 1 }), Outcome::Unit);
        fs.apply(&Call::Flush { h: 2 });
        assert_eq!(cat(&mut fs), Outcome::Data(b"baseAB".to_vec()));
        fs.apply(&Call::Abort { h: 2 });
        assert_eq!(cat(&mut fs), Outcome::Data(b"baseA".to_vec()));
        // A replaced file is not merged into: the old handle's data is
        // dropped (fsspec orphans the old `MemoryFile`).
        let mut fs = m();
        fs.apply(&Call::OpenWrite {
            path: "/w".into(),
            mode: Mode::Overwrite,
            h: 1,
        });
        pipe(&mut fs, "/w", b"new");
        fs.apply(&Call::Write {
            h: 1,
            data: b"old".to_vec(),
        });
        assert_eq!(fs.apply(&Call::Close { h: 1 }), Outcome::Unit);
        assert_eq!(cat(&mut fs), Outcome::Data(b"new".to_vec()));
    }

    #[test]
    fn directories_and_moves() {
        let mut fs = m();
        assert_eq!(
            fs.apply(&Call::Mkdir {
                path: "/q/r".into(),
                parents: false
            }),
            Outcome::Unit
        );
        assert_eq!(
            fs.apply(&Call::Rmdir("/q".into())),
            Outcome::Err(ErrorKind::NotFound)
        );
        pipe(&mut fs, "/t/x/y", b"z");
        assert_eq!(
            fs.apply(&Call::Mv {
                src: "/t".into(),
                dst: "/u".into()
            }),
            Outcome::Unit
        );
        assert!(fs.dirs.contains("/u/x") && fs.dirs.contains("/u") && !fs.exists("/t"));
        assert_eq!(
            fs.apply(&Call::Mv {
                src: "/u".into(),
                dst: "/u/in".into()
            }),
            Outcome::Err(ErrorKind::InvalidInput)
        );
        pipe(&mut fs, "/f", b"1");
        assert_eq!(
            fs.apply(&Call::Mkdir {
                path: "/f/g".into(),
                parents: true
            }),
            Outcome::Err(ErrorKind::NotADirectory)
        );
        assert_eq!(
            fs.apply(&Call::OpenRead {
                path: "/f/g".into(),
                h: 9
            }),
            Outcome::Err(ErrorKind::AlreadyExists)
        );
    }
}
