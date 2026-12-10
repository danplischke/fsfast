//! `HostFs`: the simulated filesystem for hosts that are not a world: the
//! Python bridge's `SimFileSystem` and the CLI's `sim://` backend
//! (docs/DST_PLAN.md section 8.7 "a generic `SimFileSystem` over `SimFs`
//! ... for the cheap first tier", and section 8.9).
//!
//! [`crate::simfs::SimFs`] runs inside a world: it attributes every fault
//! to the client operation being polled on the world's thread and draws
//! from the world's streams, so it cannot serve a Python interpreter or a
//! CLI process running on the production multi-thread runtime. `HostFs`
//! applies the same fault catalogue (error before effect, error after
//! effect on single-operation calls, seeded latency) to the same substrate
//! (an isolated `MemoryFileSystem`), with what a real-thread host needs
//! instead of a world:
//!
//! * **named worlds**: every instance built with the same `world` name
//!   shares one store, one fault stream and one log, so two Python
//!   instances are two clients of one service, and the CLI's per-command
//!   instances see one state;
//! * **failpoints** at every call (`sim.<method>.before`, after the
//!   substrate call `sim.<method>.after`, `sim.read_at`, `sim.write`,
//!   `sim.close`; [`crate::failpoint`]): tests park a call there to position
//!   a race exactly (C1, C3, C4) or make one fail (C6);
//! * **a ground-truth log** of every mutating primitive the store was asked
//!   to perform, with whether it was applied and what the caller was told
//!   ([`LogEntry`]): the blast-radius oracle reads it, so even an attempted
//!   mutation outside the argument roots is caught, as is an overwrite
//!   with identical bytes that a before/after snapshot would miss;
//! * **two path layouts**: `posix` (fsspec memory names: `/a/b`) and
//!   `objstore` (`bucket/key`, no leading slash), so the object-store
//!   Python classes' listings cache runs over it unchanged.
//!
//! Decisions are seeded per world and are deterministic for a sequential
//! caller. Concurrent callers interleave on real threads; failpoints, not
//! seeds, position those races. Virtual time is not available on the
//! production runtime: latency is real (and zero by default). That is the
//! honest limit of the cheap tier; the simulated runtime is Phase 6 Tier B.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use fsfast_core::{
    ByteRange, Capabilities, Error, ErrorKind, FileInfo, FileSystem, FindOptions, IoHints,
    OptionReader, Options, ReadHandle, ReadOptions, Result, WriteHandle, WriteOptions,
};
use fsfast_memory::MemoryFileSystem;

use crate::failpoint;
use crate::rng::SimRng;

/// fsspec protocol names of the simulated filesystem.
pub const PROTOCOLS: &[&str] = &["sim"];

/// Error kinds a transient injected fault may have.
const KINDS: [ErrorKind; 4] = [
    ErrorKind::Io,
    ErrorKind::Timeout,
    ErrorKind::ConnectionFailed,
    ErrorKind::Throttled,
];

/// Path layout of an instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    /// fsspec memory names: `/a/b`, root `""`.
    Posix,
    /// Object-store names: `bucket/key`, no leading slash.
    ObjectStore,
}

/// One mutating primitive the store was asked to perform.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogEntry {
    /// Order in the world.
    pub seq: u64,
    /// Primitive (`pipe_file`, `rm_file`, `mkdir`, `makedirs`, `rmdir`,
    /// `cp_file`, `mv_file`, `touch`, `close` (a write handle's close),
    /// `write-dropped` (dropped unclosed: memory publishes), `abort`).
    pub op: &'static str,
    /// The paths it may change, in the layout of the instance that asked.
    pub paths: Vec<String>,
    /// Whether the substrate applied it.
    pub applied: bool,
    /// What the caller was told: `ok` or the error kind.
    pub reported: String,
    /// An injected fault, if any: `before:<kind>` / `after:<kind>` /
    /// `failpoint:<name>`.
    pub injected: Option<String>,
}

#[derive(Debug, Clone, Copy)]
struct Faults {
    before: f64,
    after: f64,
    latency_ms: u64,
}

/// The shared state of one named world.
#[derive(Debug)]
pub struct HostWorld {
    name: String,
    store: MemoryFileSystem,
    rng: SimRng,
    faults: Mutex<Faults>,
    log: Mutex<Vec<LogEntry>>,
    seq: AtomicU64,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

static WORLDS: LazyLock<Mutex<HashMap<String, Arc<HostWorld>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static ANON: AtomicU64 = AtomicU64::new(1);

impl HostWorld {
    fn new(name: String, seed: u64) -> Self {
        HostWorld {
            name,
            store: MemoryFileSystem::new_isolated(),
            rng: SimRng::new(seed),
            faults: Mutex::new(Faults {
                before: 0.0,
                after: 0.0,
                latency_ms: 0,
            }),
            log: Mutex::new(Vec::new()),
            seq: AtomicU64::new(0),
        }
    }

    /// The world's name.
    pub fn name(&self) -> &str {
        &self.name
    }

    fn push(&self, mut e: LogEntry) {
        e.seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        lock(&self.log).push(e);
    }
}

/// The world named `name`, created with `seed` if it does not exist.
pub fn world(name: &str, seed: u64) -> Arc<HostWorld> {
    lock(&WORLDS)
        .entry(name.to_owned())
        .or_insert_with(|| Arc::new(HostWorld::new(name.to_owned(), seed)))
        .clone()
}

/// Forget the world named `name` (instances still holding it keep it).
pub fn drop_world(name: &str) {
    lock(&WORLDS).remove(name);
}

/// The simulated filesystem (see the module docs).
#[derive(Debug, Clone)]
pub struct HostFs {
    world: Arc<HostWorld>,
    layout: Layout,
}

/// What a call is, for the wrapper.
#[derive(Clone, Copy)]
struct Call {
    op: &'static str,
    /// Logged as a mutation.
    mutates: bool,
    /// One substrate operation: may fail after its effect.
    single: bool,
}

const fn read(op: &'static str) -> Call {
    Call {
        op,
        mutates: false,
        single: false,
    }
}

const fn mutation(op: &'static str) -> Call {
    Call {
        op,
        mutates: true,
        single: true,
    }
}

impl HostFs {
    /// An instance of `world` with `layout`.
    pub fn new(world: Arc<HostWorld>, layout: Layout) -> Self {
        HostFs { world, layout }
    }

    /// Build from options: `world` (name; default: a fresh private world),
    /// `seed` (int, used when the world is created), `layout` (`posix` or
    /// `objstore`), `fault_before`, `fault_after` (probabilities, applied
    /// to the world), `latency_ms` (maximum seeded real-time latency per
    /// call). Unknown options are errors.
    pub fn from_options(opts: Options) -> Result<Self> {
        let mut r = OptionReader::new("sim", opts);
        let name = r.string("world")?;
        let seed = r.u64("seed")?.unwrap_or(0);
        let layout = match r.string("layout")?.as_deref() {
            None | Some("posix") => Layout::Posix,
            Some("objstore") => Layout::ObjectStore,
            Some(other) => {
                return Err(Error::invalid_input(format!(
                    "sim: layout must be \"posix\" or \"objstore\", got {other:?}"
                )));
            }
        };
        let before = r.f64("fault_before")?;
        let after = r.f64("fault_after")?;
        let latency = r.u64("latency_ms")?;
        // fsspec's AbstractFileSystem base options mean nothing here.
        r.accept_ignored(&[
            "skip_instance_cache",
            "use_listings_cache",
            "listings_expiry_time",
            "max_paths",
        ]);
        r.finish()?;
        let name = name.unwrap_or_else(|| {
            format!(
                "anonymous-{}-{}",
                std::process::id(),
                ANON.fetch_add(1, Ordering::Relaxed)
            )
        });
        let w = world(&name, seed);
        {
            for p in [before, after].into_iter().flatten() {
                if !(0.0..=1.0).contains(&p) {
                    return Err(Error::invalid_input(format!(
                        "sim: fault probability {p} not in 0..=1"
                    )));
                }
            }
            let mut f = lock(&w.faults);
            if let Some(p) = before {
                f.before = p;
            }
            if let Some(p) = after {
                f.after = p;
            }
            if let Some(l) = latency {
                f.latency_ms = l;
            }
        }
        Ok(HostFs::new(w, layout))
    }

    /// The shared world.
    pub fn world(&self) -> &Arc<HostWorld> {
        &self.world
    }

    /// The ground-truth log so far.
    pub fn log(&self) -> Vec<LogEntry> {
        lock(&self.world.log).clone()
    }

    /// Empty the log.
    pub fn clear_log(&self) {
        lock(&self.world.log).clear();
    }

    /// Change the world's fault probabilities (and latency).
    pub fn set_faults(&self, before: f64, after: f64, latency_ms: Option<u64>) {
        let mut f = lock(&self.world.faults);
        f.before = before.clamp(0.0, 1.0);
        f.after = after.clamp(0.0, 1.0);
        if let Some(l) = latency_ms {
            f.latency_ms = l;
        }
    }

    /// The canonical store path of `path` (any layout, with or without
    /// `sim://`).
    pub fn to_store(&self, path: &str) -> String {
        let p = path
            .strip_prefix("sim://")
            .or_else(|| path.strip_prefix("sim:"))
            .unwrap_or(path);
        let t = p.trim_matches('/');
        if t.is_empty() {
            String::new()
        } else {
            format!("/{t}")
        }
    }

    /// `name` (a store path) in this instance's layout.
    pub fn to_outer(&self, name: &str) -> String {
        match self.layout {
            Layout::Posix => name.to_owned(),
            Layout::ObjectStore => name.trim_start_matches('/').to_owned(),
        }
    }

    /// fsspec `_strip_protocol` of this instance's layout.
    pub fn strip_protocol(&self, path: &str) -> String {
        self.to_outer(&self.to_store(path))
    }

    fn outer_info(&self, mut i: FileInfo) -> FileInfo {
        i.name = self.to_outer(&i.name);
        i
    }

    fn draw_kind(&self) -> ErrorKind {
        *self.world.rng.pick(&KINDS)
    }

    async fn latency(&self) {
        let max = lock(&self.world.faults).latency_ms;
        if max > 0 {
            let ms = self.world.rng.range(0, max);
            if ms > 0 {
                tokio::time::sleep(Duration::from_millis(ms)).await;
            }
        }
    }

    fn record(
        &self,
        call: Call,
        paths: &[String],
        applied: bool,
        reported: &Result<()>,
        inj: Option<String>,
    ) {
        if !call.mutates {
            return;
        }
        self.world.push(LogEntry {
            seq: 0,
            op: call.op,
            paths: paths.iter().map(|p| self.to_outer(p)).collect(),
            applied,
            reported: match reported {
                Ok(()) => "ok".to_owned(),
                Err(e) => format!("{:?}", e.kind()),
            },
            injected: inj,
        });
    }

    /// Failpoint, latency and fault before a call's effect.
    async fn pre(&self, call: Call, paths: &[String]) -> Result<()> {
        let before = format!("sim.{}.before", call.op);
        if let Err(e) = failpoint::eval_async(&before).await {
            self.record(
                call,
                paths,
                false,
                &Err(e.clone_kind()),
                Some(format!("failpoint:{before}")),
            );
            return Err(e);
        }
        self.latency().await;
        let p_before = lock(&self.world.faults).before;
        if p_before > 0.0 && self.world.rng.chance(p_before) {
            let kind = self.draw_kind();
            let e = Error::new(
                kind,
                format!("injected fault (before effect) in {}", call.op),
            );
            self.record(
                call,
                paths,
                false,
                &Err(e.clone_kind()),
                Some(format!("before:{kind:?}")),
            );
            return Err(e);
        }
        Ok(())
    }

    /// Failpoint and fault after a call's effect, and the log.
    async fn post<T>(&self, call: Call, paths: &[String], r: Result<T>) -> Result<T> {
        let after = format!("sim.{}.after", call.op);
        let fp = failpoint::eval_async(&after).await;
        match (r, fp) {
            (Ok(_), Err(e)) => {
                self.record(
                    call,
                    paths,
                    true,
                    &Err(e.clone_kind()),
                    Some(format!("failpoint:{after}")),
                );
                Err(e)
            }
            (Ok(v), Ok(())) => {
                let p_after = lock(&self.world.faults).after;
                if call.single && p_after > 0.0 && self.world.rng.chance(p_after) {
                    let kind = self.draw_kind();
                    let e = Error::new(
                        kind,
                        format!("injected fault (after effect) in {}", call.op),
                    );
                    self.record(
                        call,
                        paths,
                        true,
                        &Err(e.clone_kind()),
                        Some(format!("after:{kind:?}")),
                    );
                    return Err(e);
                }
                self.record(call, paths, true, &Ok(()), None);
                Ok(v)
            }
            (Err(e), _) => {
                self.record(call, paths, false, &Err(e.clone_kind()), None);
                Err(e)
            }
        }
    }

    /// Run one call: [`HostFs::pre`], the substrate call, [`HostFs::post`].
    async fn call<T, Fut>(&self, call: Call, paths: &[String], fut: Fut) -> Result<T>
    where
        Fut: Future<Output = Result<T>>,
    {
        self.pre(call, paths).await?;
        let r = fut.await;
        self.post(call, paths, r).await
    }
}

/// `Error` is not `Clone`; the log only needs the kind.
trait CloneKind {
    fn clone_kind(&self) -> Error;
}

impl CloneKind for Error {
    fn clone_kind(&self) -> Error {
        Error::new(self.kind(), self.message().to_owned())
    }
}

#[async_trait]
impl FileSystem for HostFs {
    fn protocols(&self) -> &'static [&'static str] {
        PROTOCOLS
    }

    fn capabilities(&self) -> Capabilities {
        self.world.store.capabilities()
    }

    fn io_hints(&self) -> IoHints {
        self.world.store.io_hints()
    }

    async fn info(&self, path: &str) -> Result<FileInfo> {
        let p = self.to_store(path);
        let i = self
            .call(read("info"), &[], self.world.store.info(&p))
            .await?;
        Ok(self.outer_info(i))
    }

    async fn ls(&self, path: &str) -> Result<Vec<FileInfo>> {
        let p = self.to_store(path);
        let v = self.call(read("ls"), &[], self.world.store.ls(&p)).await?;
        Ok(v.into_iter().map(|i| self.outer_info(i)).collect())
    }

    async fn find(&self, path: &str, opts: &FindOptions) -> Result<Vec<FileInfo>> {
        let p = self.to_store(path);
        let v = self
            .call(read("find"), &[], self.world.store.find(&p, opts))
            .await?;
        Ok(v.into_iter().map(|i| self.outer_info(i)).collect())
    }

    async fn open_read(&self, path: &str, opts: &ReadOptions) -> Result<Arc<dyn ReadHandle>> {
        let p = self.to_store(path);
        let h = self
            .call(read("open_read"), &[], self.world.store.open_read(&p, opts))
            .await?;
        let info = self.outer_info(h.info().clone());
        Ok(Arc::new(HostReadHandle {
            inner: h,
            info,
            fs: self.clone(),
        }))
    }

    async fn open_write(&self, path: &str, opts: &WriteOptions) -> Result<Box<dyn WriteHandle>> {
        let p = self.to_store(path);
        // Opening changes nothing yet; the close is logged.
        let h = self
            .call(
                read("open_write"),
                &[],
                self.world.store.open_write(&p, opts),
            )
            .await?;
        Ok(Box::new(HostWriteHandle {
            inner: Some(h),
            path: p,
            fs: self.clone(),
        }))
    }

    async fn cat_file(&self, path: &str, range: ByteRange) -> Result<Bytes> {
        let p = self.to_store(path);
        self.call(read("cat_file"), &[], self.world.store.cat_file(&p, range))
            .await
    }

    async fn cat_ranges(&self, path: &str, ranges: &[Range<u64>]) -> Result<Vec<Bytes>> {
        let p = self.to_store(path);
        self.call(
            read("cat_ranges"),
            &[],
            self.world.store.cat_ranges(&p, ranges),
        )
        .await
    }

    async fn pipe_file(&self, path: &str, data: Bytes, opts: &WriteOptions) -> Result<()> {
        let p = self.to_store(path);
        let paths = [p.clone()];
        self.call(
            mutation("pipe_file"),
            &paths,
            self.world.store.pipe_file(&p, data, opts),
        )
        .await
    }

    async fn rm_file(&self, path: &str) -> Result<()> {
        let p = self.to_store(path);
        let paths = [p.clone()];
        self.call(mutation("rm_file"), &paths, self.world.store.rm_file(&p))
            .await
    }

    async fn rm_files(&self, paths: &[String]) -> Vec<Result<()>> {
        // One call per path: a batch may then apply in part, and each
        // path is logged with its own outcome.
        let mut out = Vec::with_capacity(paths.len());
        for path in paths {
            let p = self.to_store(path);
            let ps = [p.clone()];
            out.push(
                self.call(mutation("rm_files"), &ps, self.world.store.rm_file(&p))
                    .await,
            );
        }
        out
    }

    async fn mkdir(&self, path: &str, create_parents: bool) -> Result<()> {
        let p = self.to_store(path);
        let paths = [p.clone()];
        self.call(
            mutation("mkdir"),
            &paths,
            self.world.store.mkdir(&p, create_parents),
        )
        .await
    }

    async fn makedirs(&self, path: &str, exist_ok: bool) -> Result<()> {
        let p = self.to_store(path);
        let paths = [p.clone()];
        self.call(
            mutation("makedirs"),
            &paths,
            self.world.store.makedirs(&p, exist_ok),
        )
        .await
    }

    async fn rmdir(&self, path: &str) -> Result<()> {
        let p = self.to_store(path);
        let paths = [p.clone()];
        self.call(mutation("rmdir"), &paths, self.world.store.rmdir(&p))
            .await
    }

    async fn cp_file(&self, src: &str, dst: &str) -> Result<()> {
        let (s, d) = (self.to_store(src), self.to_store(dst));
        let paths = [d.clone()];
        self.call(
            mutation("cp_file"),
            &paths,
            self.world.store.cp_file(&s, &d),
        )
        .await
    }

    async fn mv_file(&self, src: &str, dst: &str) -> Result<()> {
        let (s, d) = (self.to_store(src), self.to_store(dst));
        let paths = [s.clone(), d.clone()];
        self.call(
            mutation("mv_file"),
            &paths,
            self.world.store.mv_file(&s, &d),
        )
        .await
    }

    async fn touch(&self, path: &str, truncate: bool) -> Result<()> {
        let p = self.to_store(path);
        let paths = [p.clone()];
        self.call(
            mutation("touch"),
            &paths,
            self.world.store.touch(&p, truncate),
        )
        .await
    }

    fn invalidate_cache(&self, path: Option<&str>) {
        let p = path.map(|p| self.to_store(p));
        self.world.store.invalidate_cache(p.as_deref());
    }

    async fn close(&self) -> Result<()> {
        Ok(())
    }
}

/// Read handle: `sim.read_at` failpoint, faults before each read.
struct HostReadHandle {
    inner: Arc<dyn ReadHandle>,
    info: FileInfo,
    fs: HostFs,
}

impl std::fmt::Debug for HostReadHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostReadHandle")
            .field("name", &self.info.name)
            .finish()
    }
}

#[async_trait]
impl ReadHandle for HostReadHandle {
    fn info(&self) -> &FileInfo {
        &self.info
    }

    fn io_hints(&self) -> IoHints {
        self.inner.io_hints()
    }

    async fn read_at(&self, offset: u64, len: usize) -> Result<Bytes> {
        self.fs
            .call(read("read_at"), &[], self.inner.read_at(offset, len))
            .await
    }

    async fn current_size(&self) -> Result<Option<u64>> {
        self.inner.current_size().await
    }

    async fn close(&self) -> Result<()> {
        self.inner.close().await
    }
}

/// Write handle: `sim.write.*` / `sim.close.*` failpoints, the close is
/// logged as the mutation `write`.
struct HostWriteHandle {
    inner: Option<Box<dyn WriteHandle>>,
    /// Store path.
    path: String,
    fs: HostFs,
}

impl std::fmt::Debug for HostWriteHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostWriteHandle")
            .field("path", &self.path)
            .finish()
    }
}

fn closed() -> Error {
    Error::new(ErrorKind::InvalidInput, "write handle already closed")
}

#[async_trait]
impl WriteHandle for HostWriteHandle {
    async fn write(&mut self, data: Bytes) -> Result<()> {
        let fs = self.fs.clone();
        let h = self.inner.as_mut().ok_or_else(closed)?;
        fs.call(read("write"), &[], h.write(data)).await
    }

    async fn flush(&mut self) -> Result<()> {
        let h = self.inner.as_mut().ok_or_else(closed)?;
        h.flush().await
    }

    async fn close(&mut self) -> Result<()> {
        if self.inner.is_none() {
            return Err(closed());
        }
        let fs = self.fs.clone();
        let paths = [self.path.clone()];
        let call = Call {
            op: "close",
            mutates: true,
            single: true,
        };
        // A failure before the effect keeps the handle, so the caller may
        // still abort it.
        fs.pre(call, &paths).await?;
        let mut h = self.inner.take().ok_or_else(closed)?;
        let r = h.close().await;
        fs.post(call, &paths, r).await
    }

    async fn abort(&mut self) -> Result<()> {
        match self.inner.take() {
            Some(mut h) => h.abort().await,
            None => Ok(()),
        }
    }

    fn bytes_written(&self) -> u64 {
        self.inner.as_ref().map_or(0, |h| h.bytes_written())
    }
}

impl Drop for HostWriteHandle {
    fn drop(&mut self) {
        if self.inner.is_some() {
            // The substrate (memory) publishes a dropped handle's data.
            self.fs.world.push(LogEntry {
                seq: 0,
                op: "write-dropped",
                paths: vec![self.fs.to_outer(&self.path)],
                applied: true,
                reported: "dropped".to_owned(),
                injected: None,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(pairs: &[(&str, fsfast_core::Value)]) -> Options {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.clone()))
            .collect()
    }

    fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap()
    }

    #[test]
    fn named_worlds_share_state_and_log() {
        let name = "hostfs-test-shared";
        let a = HostFs::from_options(opts(&[("world", name.into())])).unwrap();
        let b = HostFs::from_options(opts(&[
            ("world", name.into()),
            ("layout", "objstore".into()),
        ]))
        .unwrap();
        rt().block_on(async {
            a.pipe_file(
                "sim:///r1/x",
                Bytes::from_static(b"1"),
                &WriteOptions::default(),
            )
            .await
            .unwrap();
            let i = b.info("r1/x").await.unwrap();
            assert_eq!(i.name, "r1/x", "objstore layout");
            assert_eq!(a.info("/r1/x").await.unwrap().name, "/r1/x");
            let mut w = b
                .open_write("r1/y", &WriteOptions::default())
                .await
                .unwrap();
            w.write(Bytes::from_static(b"yy")).await.unwrap();
            w.close().await.unwrap();
            b.mv_file("r1/y", "r2/z").await.unwrap();
        });
        let log = a.log();
        let ops: Vec<_> = log.iter().map(|e| (e.op, e.paths.clone())).collect();
        assert_eq!(
            ops,
            vec![
                ("pipe_file", vec!["/r1/x".to_owned()]),
                ("close", vec!["r1/y".to_owned()]),
                ("mv_file", vec!["r1/y".to_owned(), "r2/z".to_owned()]),
            ]
        );
        assert!(log.iter().all(|e| e.applied && e.reported == "ok"));
        drop_world(name);
    }

    #[test]
    fn faults_are_seeded_and_logged() {
        let run = |name: &str| {
            let fs = HostFs::from_options(opts(&[
                ("world", name.into()),
                ("seed", 42i64.into()),
                ("fault_before", 0.3.into()),
                ("fault_after", 0.3.into()),
            ]))
            .unwrap();
            let r = rt().block_on(async {
                let mut out = Vec::new();
                for i in 0..40 {
                    out.push(
                        fs.pipe_file(&format!("/f{i}"), Bytes::new(), &WriteOptions::default())
                            .await
                            .map_err(|e| e.kind()),
                    );
                }
                out
            });
            let log = fs.log();
            drop_world(name);
            (r, log)
        };
        let (a, la) = run("hostfs-test-faults-1");
        let (b, lb) = run("hostfs-test-faults-2");
        assert_eq!(a, b, "same seed, same decisions");
        assert_eq!(la, lb);
        assert!(la.iter().any(|e| !e.applied), "a before-effect fault");
        assert!(
            la.iter().any(|e| e.applied
                && e.injected
                    .as_deref()
                    .is_some_and(|i| i.starts_with("after:"))),
            "an after-effect fault"
        );
    }

    #[test]
    fn failpoint_after_effect_reports_an_error_for_an_applied_call() {
        let fs = HostFs::from_options(Options::new()).unwrap();
        crate::failpoint::configure("sim.rmdir.after", "1*error(timeout)").unwrap();
        let r = rt().block_on(async {
            fs.mkdir("/d", true).await.unwrap();
            fs.rmdir("/d").await
        });
        assert_eq!(r.unwrap_err().kind(), ErrorKind::Timeout);
        let e = fs.log().pop().unwrap();
        assert_eq!(e.op, "rmdir");
        assert!(e.applied, "the substrate applied it");
        assert_eq!(e.reported, "Timeout");
        crate::failpoint::configure("sim.rmdir.after", "off").unwrap();
    }

    #[test]
    fn options_are_strict() {
        assert!(HostFs::from_options(opts(&[("nope", 1i64.into())])).is_err());
        assert!(HostFs::from_options(opts(&[("layout", "weird".into())])).is_err());
        assert!(HostFs::from_options(opts(&[("fault_before", 2.0.into())])).is_err());
    }
}
