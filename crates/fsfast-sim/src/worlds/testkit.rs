//! The testkit meta-world (docs/DST_PLAN.md section 8.1, Phase 1): the
//! `fsfast-testkit` conformance suite run under the simulator, over a
//! Phase 1 [`SimFs`] around `fsfast-memory` (memory's overrides, or core's
//! default bodies through [`DefaultsFs`]), with seeded latency, capability
//! masks, perturbation and `parallelism`.
//!
//! * Zero faults: the suite must pass for every seed and `parallelism`.
//! * One semantic fault per seed ([`Fault`]): the suite must fail, in the
//!   check named for that fault. A fault the suite lets through is a
//!   finding against the testkit ("a check that passes a broken
//!   backend"), tagged `testkit-misses:<fault>`: counted in `testkit` for the known
//!   misses ([`KNOWN_MISSES`]), a failure for any other miss and always in
//!   `testkit-strict`.
//!
//! `put_get_large` is always skipped: it reads and writes its local files
//! with `std::fs` while the default `put_file`/`get_file` go through the
//! simulated local disk, so the two sides would not see each other (see
//! docs/dst/phase1-candidates.md).

use std::ops::Range;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use fsfast_core::{
    ByteRange, Capabilities, ErrorKind, FileInfo, FileSystem, FindOptions, IoHints, ReadHandle,
    ReadOptions, Result, WriteHandle, WriteMode, WriteOptions,
};
use fsfast_memory::MemoryFileSystem;
use fsfast_testkit::{CheckStatus, SuiteConfig, run_suite};

/// Faults the suite is known to miss (open finding F-p1-013,
/// docs/dst/findings.md): counted, not failed, in the base world. Remove a
/// fault from here when the testkit gap is closed (F-p1-012,
/// `MkdirAlwaysParents`, is fixed and no longer listed).
const KNOWN_MISSES: &[Fault] = &[Fault::InfoDeepPathsMissing];

use crate::cover::{self, Cover, sometimes};
use crate::defaults::DefaultsFs;
use crate::handles::{CapsMask, SimConfig, SimCtx};
use crate::sched::PerturbConfig;
use crate::simfs::SimFs;
use crate::trace::Tag;
use crate::world::{Body, Sim, WorldSpec};

/// The world registration (testkit misses counted, not failed).
pub const WORLD: WorldSpec = WorldSpec {
    name: "testkit",
    about: "fsfast-testkit suite over SimFs(memory) and core defaults; zero faults must pass, each semantic fault must be caught",
    body,
};

/// The same world, failing when the suite misses a fault.
pub const WORLD_STRICT: WorldSpec = WorldSpec {
    name: "testkit-strict",
    about: "the testkit world, failing when the suite passes a broken backend",
    body: body_strict,
};

fn body(sim: Sim) -> Body {
    Box::pin(run(sim, false))
}

fn body_strict(sim: Sim) -> Body {
    Box::pin(run(sim, true))
}

/// A semantic fault: a plausible backend bug, and the check that must
/// catch it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// Flip one byte of the third range returned by `cat_ranges`.
    CorruptCatRanges,
    /// `rm_files` reports success for missing paths.
    RmFilesIgnoresMissing,
    /// `ls` of a missing path returns an empty list.
    LsMissingIsEmpty,
    /// `find` returns unsorted results.
    FindUnsorted,
    /// `info` reports names with a trailing slash for directories.
    InfoTrailingSlash,
    /// `rmdir` silently succeeds on non-empty directories.
    RmdirIgnoresNotEmpty,
    /// `cat_file` hangs.
    CatHangs,
    /// `abort` on a write handle publishes the data.
    AbortKeepsData,
    /// `cp_file(p, p)` truncates the file.
    CpOntoItselfTruncates,
    /// A handle's `read_at` returns one byte less than asked in the middle
    /// of the file (an exact-length contract violation).
    ReadAtShort,
    /// `info` reports a file one byte larger than it is.
    InfoSizeOffByOne,
    /// `cat_file` ignores the end of a bounded range.
    BoundedRangeIgnoresEnd,
    /// `mv_file` copies and keeps the source.
    MvKeepsSource,
    /// `touch(truncate=True)` leaves an existing file's content.
    TouchNeverTruncates,
    /// `open_write` in create-new mode overwrites an existing file.
    CreateNewOverwrites,
    /// `open_write` in append mode overwrites.
    AppendOverwrites,
    /// `find` ignores `maxdepth`.
    FindIgnoresMaxdepth,
    /// `exists` is true for missing paths.
    ExistsAlwaysTrue,
    /// `rm_file` of a missing path succeeds.
    RmFileIgnoresMissing,
    /// A write handle's `bytes_written` stays at 0.
    BytesWrittenZero,
    /// `ls` of a directory includes the directory itself.
    LsIncludesSelf,
    /// `mkdir(create_parents=False)` creates missing parents.
    MkdirAlwaysParents,
    /// `makedirs(exist_ok=False)` succeeds on an existing directory.
    MakedirsIgnoresExistOk,
    /// A handle's `read_ranges` drops the last range.
    ReadRangesDropsLast,
    /// A handle's `read_at` past EOF fails instead of returning empty.
    ReadAtPastEofFails,
    /// `info` fails with `NotFound` for paths more than four components
    /// deep (a path-depth-dependent bug).
    InfoDeepPathsMissing,
}

impl Fault {
    /// Every fault with the checks expected to catch it.
    pub const ALL: &'static [(Fault, &'static [&'static str])] = &[
        (Fault::CorruptCatRanges, &["cat_ranges"]),
        (Fault::RmFilesIgnoresMissing, &["rm_files_batch"]),
        (Fault::LsMissingIsEmpty, &["ls"]),
        (Fault::FindUnsorted, &["find"]),
        (Fault::InfoTrailingSlash, &["info"]),
        (Fault::RmdirIgnoresNotEmpty, &["mkdir_rmdir"]),
        (Fault::CatHangs, &["pipe_cat_roundtrip"]),
        (Fault::AbortKeepsData, &["open_write_abort"]),
        (Fault::CpOntoItselfTruncates, &["cp_file"]),
        (
            Fault::ReadAtShort,
            &["concurrent_read_at", "read_at_eof", "read_ranges_large"],
        ),
        (Fault::InfoSizeOffByOne, &["info"]),
        (Fault::BoundedRangeIgnoresEnd, &["cat_file_ranges"]),
        (Fault::MvKeepsSource, &["mv_file"]),
        (Fault::TouchNeverTruncates, &["touch"]),
        (Fault::CreateNewOverwrites, &["open_write_create_new"]),
        (Fault::AppendOverwrites, &["open_write_append"]),
        (Fault::FindIgnoresMaxdepth, &["find"]),
        (Fault::ExistsAlwaysTrue, &["exists"]),
        (Fault::RmFileIgnoresMissing, &["rm_file"]),
        (Fault::BytesWrittenZero, &["open_write_stream"]),
        (Fault::LsIncludesSelf, &["ls"]),
        (Fault::MkdirAlwaysParents, &["mkdir_rmdir"]),
        (Fault::MakedirsIgnoresExistOk, &["makedirs"]),
        (Fault::ReadRangesDropsLast, &["read_ranges_large"]),
        (Fault::ReadAtPastEofFails, &["read_at_eof"]),
        (Fault::InfoDeepPathsMissing, &["info", "find"]),
    ];
}

/// A backend with one semantic fault over any inner filesystem (provided
/// methods forward to the inner one, so core defaults stay in play when
/// the inner one is a [`DefaultsFs`]).
#[derive(Debug)]
struct Broken {
    inner: Arc<dyn FileSystem>,
    fault: Option<Fault>,
}

impl Broken {
    fn is(&self, f: Fault) -> bool {
        self.fault == Some(f)
    }
}

/// A write handle whose `abort` closes, or whose `bytes_written` is 0.
#[derive(Debug)]
struct BrokenWrite {
    inner: Box<dyn WriteHandle>,
    fault: Fault,
}

#[fsfast_core::async_trait]
impl WriteHandle for BrokenWrite {
    async fn write(&mut self, data: Bytes) -> Result<()> {
        self.inner.write(data).await
    }
    async fn flush(&mut self) -> Result<()> {
        self.inner.flush().await
    }
    async fn close(&mut self) -> Result<()> {
        self.inner.close().await
    }
    async fn abort(&mut self) -> Result<()> {
        if self.fault == Fault::AbortKeepsData {
            self.inner.close().await
        } else {
            self.inner.abort().await
        }
    }
    fn bytes_written(&self) -> u64 {
        if self.fault == Fault::BytesWrittenZero {
            0
        } else {
            self.inner.bytes_written()
        }
    }
}

/// A read handle with a read-side fault.
#[derive(Debug)]
struct BrokenRead {
    inner: Arc<dyn ReadHandle>,
    fault: Fault,
}

#[fsfast_core::async_trait]
impl ReadHandle for BrokenRead {
    fn info(&self) -> &FileInfo {
        self.inner.info()
    }
    fn io_hints(&self) -> IoHints {
        self.inner.io_hints()
    }
    async fn read_at(&self, offset: u64, len: usize) -> Result<Bytes> {
        let size = self.inner.size();
        if self.fault == Fault::ReadAtPastEofFails && offset >= size && len > 0 {
            return Err(fsfast_core::Error::invalid_input("read past end of file"));
        }
        let b = self.inner.read_at(offset, len).await?;
        if self.fault == Fault::ReadAtShort && b.len() > 1 && offset + (len as u64) < size {
            return Ok(b.slice(..b.len() - 1));
        }
        Ok(b)
    }
    async fn read_ranges(&self, ranges: &[Range<u64>]) -> Result<Vec<Bytes>> {
        let mut v = self.inner.read_ranges(ranges).await?;
        if self.fault == Fault::ReadRangesDropsLast && v.len() > 1 {
            v.pop();
        }
        Ok(v)
    }
    async fn close(&self) -> Result<()> {
        self.inner.close().await
    }
}

#[fsfast_core::async_trait]
impl FileSystem for Broken {
    fn protocols(&self) -> &'static [&'static str] {
        self.inner.protocols()
    }
    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }
    fn io_hints(&self) -> IoHints {
        self.inner.io_hints()
    }
    async fn info(&self, path: &str) -> Result<FileInfo> {
        if self.is(Fault::InfoDeepPathsMissing) && path.trim_matches('/').split('/').count() > 4 {
            return Err(fsfast_core::Error::not_found(path));
        }
        let mut i = self.inner.info(path).await?;
        if self.is(Fault::InfoTrailingSlash) && i.is_dir() {
            i.name.push('/');
        }
        if self.is(Fault::InfoSizeOffByOne) && !i.is_dir() {
            i.size += 1;
        }
        Ok(i)
    }
    async fn ls(&self, path: &str) -> Result<Vec<FileInfo>> {
        match self.inner.ls(path).await {
            Err(e) if self.is(Fault::LsMissingIsEmpty) && e.kind() == ErrorKind::NotFound => {
                Ok(Vec::new())
            }
            Ok(mut v) if self.is(Fault::LsIncludesSelf) => {
                if let Ok(me) = self.inner.info(path).await
                    && me.is_dir()
                {
                    v.insert(0, me);
                }
                Ok(v)
            }
            r => r,
        }
    }
    async fn find(&self, path: &str, opts: &FindOptions) -> Result<Vec<FileInfo>> {
        let o = if self.is(Fault::FindIgnoresMaxdepth) {
            FindOptions {
                maxdepth: None,
                withdirs: opts.withdirs,
            }
        } else {
            *opts
        };
        let mut v = self.inner.find(path, &o).await?;
        if self.is(Fault::FindUnsorted) {
            v.reverse();
        }
        Ok(v)
    }
    async fn exists(&self, path: &str) -> Result<bool> {
        if self.is(Fault::ExistsAlwaysTrue) {
            return Ok(true);
        }
        self.inner.exists(path).await
    }
    async fn open_read(&self, path: &str, opts: &ReadOptions) -> Result<Arc<dyn ReadHandle>> {
        let h = self.inner.open_read(path, opts).await?;
        match self.fault {
            Some(
                f @ (Fault::ReadAtShort | Fault::ReadRangesDropsLast | Fault::ReadAtPastEofFails),
            ) => Ok(Arc::new(BrokenRead { inner: h, fault: f })),
            _ => Ok(h),
        }
    }
    async fn open_write(&self, path: &str, opts: &WriteOptions) -> Result<Box<dyn WriteHandle>> {
        let mut o = opts.clone();
        if (self.is(Fault::CreateNewOverwrites) && o.mode == WriteMode::CreateNew)
            || (self.is(Fault::AppendOverwrites) && o.mode == WriteMode::Append)
        {
            o.mode = WriteMode::Overwrite;
        }
        let w = self.inner.open_write(path, &o).await?;
        match self.fault {
            Some(f @ (Fault::AbortKeepsData | Fault::BytesWrittenZero)) => {
                Ok(Box::new(BrokenWrite { inner: w, fault: f }))
            }
            _ => Ok(w),
        }
    }
    async fn cat_file(&self, path: &str, range: ByteRange) -> Result<Bytes> {
        if self.is(Fault::CatHangs) {
            tokio::time::sleep(Duration::from_secs(24 * 3600)).await;
        }
        let r = match range {
            ByteRange::Bounded { start, .. } if self.is(Fault::BoundedRangeIgnoresEnd) => {
                ByteRange::From(start)
            }
            r => r,
        };
        self.inner.cat_file(path, r).await
    }
    async fn cat_ranges(&self, path: &str, ranges: &[Range<u64>]) -> Result<Vec<Bytes>> {
        let mut v = self.inner.cat_ranges(path, ranges).await?;
        if self.is(Fault::CorruptCatRanges) && v.len() > 2 && v[2].len() > 7 {
            let mut b = v[2].to_vec();
            b[7] ^= 0x01;
            v[2] = Bytes::from(b);
        }
        Ok(v)
    }
    async fn pipe_file(&self, path: &str, data: Bytes, opts: &WriteOptions) -> Result<()> {
        let mut o = opts.clone();
        if (self.is(Fault::CreateNewOverwrites) && o.mode == WriteMode::CreateNew)
            || (self.is(Fault::AppendOverwrites) && o.mode == WriteMode::Append)
        {
            o.mode = WriteMode::Overwrite;
        }
        self.inner.pipe_file(path, data, &o).await
    }
    async fn rm_file(&self, path: &str) -> Result<()> {
        match self.inner.rm_file(path).await {
            Err(e) if self.is(Fault::RmFileIgnoresMissing) && e.kind() == ErrorKind::NotFound => {
                Ok(())
            }
            r => r,
        }
    }
    async fn rm_files(&self, paths: &[String]) -> Vec<Result<()>> {
        let out = self.inner.rm_files(paths).await;
        if self.is(Fault::RmFilesIgnoresMissing) || self.is(Fault::RmFileIgnoresMissing) {
            return out
                .into_iter()
                .map(|r| match r {
                    Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
                    r => r,
                })
                .collect();
        }
        out
    }
    async fn mkdir(&self, path: &str, create_parents: bool) -> Result<()> {
        let parents = create_parents || self.is(Fault::MkdirAlwaysParents);
        self.inner.mkdir(path, parents).await
    }
    async fn makedirs(&self, path: &str, exist_ok: bool) -> Result<()> {
        let ok = exist_ok || self.is(Fault::MakedirsIgnoresExistOk);
        self.inner.makedirs(path, ok).await
    }
    async fn rmdir(&self, path: &str) -> Result<()> {
        match self.inner.rmdir(path).await {
            Err(e)
                if self.is(Fault::RmdirIgnoresNotEmpty)
                    && e.kind() == ErrorKind::DirectoryNotEmpty =>
            {
                Ok(())
            }
            r => r,
        }
    }
    async fn cp_file(&self, src: &str, dst: &str) -> Result<()> {
        if self.is(Fault::CpOntoItselfTruncates)
            && fsfast_core::path::normalize(src) == fsfast_core::path::normalize(dst)
        {
            return self
                .inner
                .pipe_file(dst, Bytes::new(), &WriteOptions::default())
                .await;
        }
        self.inner.cp_file(src, dst).await
    }
    async fn mv_file(&self, src: &str, dst: &str) -> Result<()> {
        if self.is(Fault::MvKeepsSource) {
            return self.inner.cp_file(src, dst).await;
        }
        self.inner.mv_file(src, dst).await
    }
    async fn put_file(&self, local: &Path, remote: &str, opts: &WriteOptions) -> Result<()> {
        self.inner.put_file(local, remote, opts).await
    }
    async fn get_file(&self, remote: &str, local: &Path) -> Result<()> {
        self.inner.get_file(remote, local).await
    }
    async fn touch(&self, path: &str, truncate: bool) -> Result<()> {
        if self.is(Fault::TouchNeverTruncates) && truncate && self.inner.exists(path).await? {
            return Ok(());
        }
        self.inner.touch(path, truncate).await
    }
}

async fn run(sim: Sim, strict: bool) {
    cover::declare(&sim, &["testkit:clean-pass", "testkit:fault-caught"]);
    let r = &sim.streams().swarm;
    let rc = sim.cfg();
    let faulty = !rc.no_faults && r.chance(0.75);
    let fault = faulty.then(|| *r.pick(Fault::ALL));
    let via_defaults = r.chance(0.5);
    let parallelism = *r.pick(&[1usize, 2, 4, 8]);
    let cfg = SimConfig {
        latency: (
            *r.pick(&[0.0, 0.3, 0.8]),
            Duration::from_millis(*r.pick(&[1, 30])),
        ),
        mask: CapsMask {
            append: r.chance(0.15),
            atomic_rename: r.chance(0.5),
            conditional_create: r.chance(0.3),
        },
        hints: r.chance(0.5).then(|| IoHints {
            request_size: *r.pick(&[1usize << 10, 4 << 10, 64 << 10]),
            max_concurrency: *r.pick(&[1usize, 4, 16]),
            coalesce_gap: *r.pick(&[0u64, 1 << 10]),
            max_coalesced: 1 << 20,
        }),
        ..SimConfig::QUIET
    };
    sim.set_perturb(PerturbConfig {
        delay_prob: *r.pick(&[0.0, 0.1, 0.3]),
        max_delays: r.range(1, 3) as u32,
        panic_at: None,
        max_blocking_yields: r.range(0, 2) as u32,
    });
    sim.trace().record_fmt(
        Tag::Note,
        format_args!(
            "testkit: fault {fault:?}, defaults {via_defaults}, parallelism {parallelism}, {cfg:?}"
        ),
    );
    let cover = Cover::new(sim.clone());
    let ctx = SimCtx::new(sim.clone(), cfg, cover, None, None);
    let mem = MemoryFileSystem::new_isolated();
    let simfs = Arc::new(SimFs::phase1(mem, ctx));
    let inner: Arc<dyn FileSystem> = if via_defaults {
        Arc::new(DefaultsFs::new(simfs))
    } else {
        simfs
    };
    let fs = Arc::new(Broken {
        inner,
        fault: fault.map(|(f, _)| f),
    });
    let mut suite = SuiteConfig::default()
        .run_id(format!("{:x}", sim.seed()))
        .parallelism(parallelism)
        .large_file_bytes(*r.pick(&[1u64 << 16, 3 << 18]))
        .skip(["put_get_large"]);
    suite.check_timeout = Duration::from_secs(600);
    suite.concurrent_reads = *r.pick(&[4usize, 32]);
    suite.max_stream_bytes = 1 << 20;
    if let Some((_, checks)) = fault {
        // The expected checks plus one other, to keep a seed short.
        let other = *r.pick(&fsfast_testkit::check_names());
        let mut only: Vec<&str> = checks.to_vec();
        if other != "put_get_large" {
            only.push(other);
        }
        suite = suite.only(only);
    }
    let report = run_suite(fs, "/tk", suite).await;
    sim.trace().record_fmt(
        Tag::Note,
        format_args!(
            "suite: {} passed, {} failed, {} skipped",
            report.passed().count(),
            report.failed().count(),
            report.skipped().count()
        ),
    );
    match fault {
        None => {
            if report.is_success() {
                sometimes(&sim, "testkit:clean-pass");
            } else {
                sim.fail(format!(
                    "the conformance suite failed on a correct backend (defaults {via_defaults}, parallelism {parallelism}):\n{}",
                    summary(&report)
                ));
            }
        }
        Some((f, checks)) => {
            let caught: Vec<&str> = checks
                .iter()
                .copied()
                .filter(|c| {
                    matches!(
                        report.outcome(c).map(|o| &o.status),
                        Some(CheckStatus::Failed(_))
                    )
                })
                .collect();
            let skipped_all = checks.iter().all(|c| {
                matches!(
                    report.outcome(c).map(|o| &o.status),
                    Some(CheckStatus::Skipped(_))
                )
            });
            if !caught.is_empty() {
                sometimes(&sim, "testkit:fault-caught");
                sometimes(&sim, &format!("testkit:caught:{f:?}"));
            } else if skipped_all {
                // The capability the fault lives in is masked this seed.
                sometimes(&sim, &format!("testkit:skipped:{f:?}"));
            } else {
                let tag = format!("testkit-misses:{f:?}");
                sim.trace()
                    .record_str(Tag::Note, &format!("violation [{tag}]"));
                sometimes(&sim, &format!("finding:{tag}"));
                let msg = format!(
                    "[{tag}] the suite passed a backend with fault {f:?} (expected one of {checks:?} to fail; defaults {via_defaults}, parallelism {parallelism}): {}",
                    summary(&report)
                );
                // Only the open findings (KNOWN_MISSES) are counted
                // in the base world; any other miss is a testkit regression
                // and fails it too.
                if strict || !KNOWN_MISSES.contains(&f) {
                    sim.fail(msg);
                } else {
                    sim.trace().record_str(Tag::Note, &msg);
                }
            }
        }
    }
}

/// The report without its wall-clock durations (which would make the
/// trace depend on the host): setup and cleanup problems, then each check
/// that ran, with its verdict.
fn summary(r: &fsfast_testkit::SuiteReport) -> String {
    let mut out = String::new();
    if let Some(e) = &r.setup_error {
        out.push_str(&format!("setup failed: {e}\n"));
    }
    for e in &r.cleanup_errors {
        out.push_str(&format!("cleanup: {e}\n"));
    }
    for o in &r.outcomes {
        match &o.status {
            CheckStatus::Passed => out.push_str(&format!("  PASS {}\n", o.name)),
            CheckStatus::Failed(m) => out.push_str(&format!("  FAIL {}: {m}\n", o.name)),
            CheckStatus::Skipped(_) => {}
        }
    }
    out
}
