//! Regression test for F-p1-003 (docs/dst/findings.md): the default
//! `FileSystem::cp_file` (`copy_via_stream`) and `FileSystem::get_file` split
//! the file into chunks at open and fetch several concurrently. On a handle
//! that is not pinned at open (`ReadHandle::current_size` returns `Some`), a
//! concurrent truncate legitimately makes a middle chunk come back short
//! (`read_at` returns `min(len, size - offset)` of the *current* size). Before
//! the fix the defaults appended the later chunks (already read in full from
//! the old version) right after the short one and returned Ok: a silently
//! shifted copy that matches no version of the source.
//!
//! An acceptable result is an error, or a copy that is a *torn* read: its
//! length is the length of some version, and every byte is the byte at that
//! offset of some version (what fsspec's sequential `get_file` can produce).
//!
//! DST reproducer: `dst replay --world core-strict --seed 0x24c`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use fsfast_core::{
    Capabilities, Error, FileInfo, FileSystem, IoHints, ReadHandle, ReadOptions, Result,
    WriteHandle, WriteOptions, async_trait,
};

const CHUNK: usize = 4;
const SIZE: usize = 4 * CHUNK;
const SRC: &str = "/src";
const DST: &str = "/dst";

/// The race: when the chunk at `at` is read, the source is first replaced by
/// a shorter version of `to` bytes. That chunk yields once before doing so,
/// so every later chunk already in flight reads the old version in full.
#[derive(Debug, Clone, Copy)]
struct Race {
    at: u64,
    to: usize,
}

type Files = Arc<Mutex<BTreeMap<String, Bytes>>>;

fn old_version() -> Bytes {
    Bytes::from((0..SIZE as u8).map(|i| b'A' + i).collect::<Vec<_>>())
}

fn new_version(len: usize) -> Bytes {
    Bytes::from((0..len as u8).map(|i| b'a' + i).collect::<Vec<_>>())
}

#[derive(Debug)]
struct UnpinnedHandle {
    info: FileInfo,
    files: Files,
    race: Race,
}

impl UnpinnedHandle {
    fn current(&self) -> Bytes {
        self.files.lock().unwrap()[SRC].clone()
    }
}

#[async_trait]
impl ReadHandle for UnpinnedHandle {
    fn info(&self) -> &FileInfo {
        &self.info
    }

    fn io_hints(&self) -> IoHints {
        IoHints {
            request_size: CHUNK,
            max_concurrency: 4,
            ..IoHints::default()
        }
    }

    async fn read_at(&self, offset: u64, len: usize) -> Result<Bytes> {
        if offset == self.race.at {
            tokio::task::yield_now().await;
            self.files
                .lock()
                .unwrap()
                .insert(SRC.into(), new_version(self.race.to));
        }
        // Unpinned: the current version, clamped to its current size.
        let cur = self.current();
        let s = (offset as usize).min(cur.len());
        let e = (offset as usize).saturating_add(len).min(cur.len());
        Ok(cur.slice(s..e))
    }

    async fn current_size(&self) -> Result<Option<u64>> {
        Ok(Some(self.current().len() as u64))
    }
}

#[derive(Debug)]
struct MapWriter {
    path: String,
    buf: Vec<u8>,
    files: Files,
}

#[async_trait]
impl WriteHandle for MapWriter {
    async fn write(&mut self, data: Bytes) -> Result<()> {
        self.buf.extend_from_slice(&data);
        Ok(())
    }

    async fn close(&mut self) -> Result<()> {
        let data = Bytes::from(std::mem::take(&mut self.buf));
        self.files.lock().unwrap().insert(self.path.clone(), data);
        Ok(())
    }

    async fn abort(&mut self) -> Result<()> {
        Ok(())
    }

    fn bytes_written(&self) -> u64 {
        self.buf.len() as u64
    }
}

#[derive(Debug)]
struct RacingFs {
    files: Files,
    race: Race,
}

impl RacingFs {
    fn new(race: Race) -> Self {
        let files: Files = Arc::default();
        files.lock().unwrap().insert(SRC.into(), old_version());
        Self { files, race }
    }

    fn get(&self, path: &str) -> Option<Bytes> {
        self.files.lock().unwrap().get(path).cloned()
    }
}

#[async_trait]
impl FileSystem for RacingFs {
    fn protocols(&self) -> &'static [&'static str] {
        &["racing"]
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::default()
    }

    async fn info(&self, path: &str) -> Result<FileInfo> {
        match self.get(path) {
            Some(b) => Ok(FileInfo::file(path, b.len() as u64)),
            None => Err(Error::not_found(path)),
        }
    }

    async fn ls(&self, path: &str) -> Result<Vec<FileInfo>> {
        Err(Error::unsupported(format!("ls {path}")))
    }

    async fn open_read(&self, path: &str, _opts: &ReadOptions) -> Result<Arc<dyn ReadHandle>> {
        let info = self.info(path).await?;
        Ok(Arc::new(UnpinnedHandle {
            info,
            files: self.files.clone(),
            race: self.race,
        }))
    }

    async fn open_write(&self, path: &str, _opts: &WriteOptions) -> Result<Box<dyn WriteHandle>> {
        Ok(Box::new(MapWriter {
            path: path.into(),
            buf: Vec::new(),
            files: self.files.clone(),
        }))
    }

    async fn rm_file(&self, path: &str) -> Result<()> {
        Err(Error::unsupported(format!("rm_file {path}")))
    }

    async fn mkdir(&self, path: &str, _create_parents: bool) -> Result<()> {
        Err(Error::unsupported(format!("mkdir {path}")))
    }

    async fn rmdir(&self, path: &str) -> Result<()> {
        Err(Error::unsupported(format!("rmdir {path}")))
    }
}

/// Whether `data` is a torn read of the two versions: the length of one of
/// them, every byte the byte at its offset of either.
fn is_torn_copy(data: &[u8], race: Race) -> bool {
    let (old, new) = (old_version(), new_version(race.to));
    (data.len() == old.len() || data.len() == new.len())
        && data
            .iter()
            .enumerate()
            .all(|(i, b)| old.get(i) == Some(b) || new.get(i) == Some(b))
}

/// The races exercised: a short middle chunk (truncate to inside chunk 1),
/// an empty chunk at an exact chunk boundary, and an empty chunk after the
/// file shrank below bytes already copied.
const RACES: &[Race] = &[
    Race {
        at: CHUNK as u64,
        to: CHUNK + 2,
    },
    Race {
        at: 2 * CHUNK as u64,
        to: 2 * CHUNK,
    },
    Race {
        at: 2 * CHUNK as u64,
        to: 2,
    },
    Race {
        at: 3 * CHUNK as u64,
        to: CHUNK + 1,
    },
];

#[tokio::test]
async fn cp_file_never_commits_a_shifted_copy() {
    for &race in RACES {
        let fs = RacingFs::new(race);
        let r = fs.cp_file(SRC, DST).await;
        if r.is_ok() {
            let got = fs.get(DST).expect("cp_file returned Ok without a target");
            assert!(
                is_torn_copy(&got, race),
                "{race:?}: cp_file returned Ok but committed {got:?} ({} bytes), \
                 not any version of the source (F-p1-003)",
                got.len()
            );
        }
    }
}

/// A fresh scratch directory for one test (no `tempfile` dependency in core).
fn scratch_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "fsfast-core-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    #[allow(clippy::disallowed_methods)] // test scaffolding on the real disk
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[allow(clippy::disallowed_methods)] // test scaffolding on the real disk
fn cleanup(dir: &Path) {
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn get_file_never_writes_a_shifted_copy() {
    let dir = scratch_dir("unpinned-short");
    let mut failures = Vec::new();
    for (i, &race) in RACES.iter().enumerate() {
        let fs = RacingFs::new(race);
        let local = dir.join(format!("download-{i}.bin"));
        if fs.get_file(SRC, &local).await.is_ok() {
            #[allow(clippy::disallowed_methods)] // test scaffolding on the real disk
            let got = std::fs::read(&local).unwrap();
            if !is_torn_copy(&got, race) {
                failures.push(format!(
                    "{race:?}: get_file returned Ok but wrote {got:?} ({} bytes)",
                    got.len()
                ));
            }
        }
    }
    cleanup(&dir);
    assert!(
        failures.is_empty(),
        "not any version of the source (F-p1-003):\n{}",
        failures.join("\n")
    );
}

/// The fix keeps the useful outcome: when the copy so far is a consistent
/// prefix ending at the file's new end, the call succeeds with that torn
/// copy (as a sequential fsspec reader would), rather than failing.
#[tokio::test]
async fn cp_file_ends_at_the_new_end_of_file() {
    for &race in &RACES[..2] {
        let fs = RacingFs::new(race);
        fs.cp_file(SRC, DST)
            .await
            .unwrap_or_else(|e| panic!("{race:?}: {e}"));
        assert_eq!(fs.get(DST).unwrap().len(), race.to, "{race:?}");
    }
}
